//! The client's selection and the drags that build it: the selection
//! shapes the paint path highlights, and the two drag state machines
//! (divider grab, text sweep) the pointer routes through.

use super::row_text::RowText;
use super::DividerHit;

/// A divider drag in flight. `Pending` is a press near a divider that has
/// not moved yet — it must not focus or forward (a divider press is not a
/// click-through); the first motion promotes it to `Active`, which
/// accumulates the pointer's signed cell delta from the press point for
/// the pump's frame-cadence application.
pub(super) enum DragState {
    Pending {
        divider: DividerHit,
        x: u16,
        y: u16,
    },
    Active {
        divider: DividerHit,
        x: u16,
        y: u16,
        applied: i32,
        pending: i32,
        /// When the last resize step was sent — the drag's send
        /// throttle. Every step is a daemon layout change that repaints
        /// the whole window, and pointer motion arrives far faster than
        /// that should happen.
        last_sent: Option<std::time::Instant>,
    },
}

/// A text-selection drag in flight — the mouse's sweep over a pane that
/// is not capturing the pointer. `Pending` is a press that has not moved
/// yet (a plain click: it must neither highlight nor copy); the first
/// motion promotes it to `Active` with the anchor the press stored, and
/// release copies the swept text. The pane id and anchor live in the
/// renderer's [`Selection::Chars`] once promoted.
pub(super) enum TextDrag {
    Pending { pane: u32, anchor: (usize, usize) },
    Active { pane: u32 },
}

/// What the client has selected on screen. Lines are the pane's ABSOLUTE
/// line coordinate — scrollback lines first (oldest at 0), then the live
/// grid's rows — the coordinate both painting and text extraction share.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Selection {
    /// Scroll mode's whole-line selection: absolute lines `a..=b`, set
    /// by `v` and extended by the scrolling viewport.
    Lines { pane: u32, a: usize, b: usize },
    /// The mouse drag's character selection: anchor and head are
    /// `(absolute line, column)`. Reading order between the two cells
    /// reverses whichever way the drag ran.
    Chars {
        pane: u32,
        anchor: (usize, usize),
        head: (usize, usize),
    },
    /// Copy mode's block selection: rows `top..=bottom`, columns
    /// `left..=right` (the v Ctrl+V span's corners normalized).
    Block {
        pane: u32,
        top: usize,
        bottom: usize,
        left: usize,
        right: usize,
    },
}

/// Where absolute line `line` is after the history evicted `evicted` lines.
/// Lines from `base` on are a frozen screen's and keep their place in it;
/// without one, pass `usize::MAX`.
pub(crate) fn shift_line(line: usize, base: usize, evicted: usize) -> usize {
    if line >= base {
        line - base + base.saturating_sub(evicted)
    } else {
        line.saturating_sub(evicted)
    }
}

impl Selection {
    /// Move every line of the selection through `f`.
    pub(crate) fn map_lines(&mut self, f: impl Fn(usize) -> usize) {
        match self {
            Selection::Lines { a, b, .. } => (*a, *b) = (f(*a), f(*b)),
            Selection::Chars { anchor, head, .. } => (anchor.0, head.0) = (f(anchor.0), f(head.0)),
            Selection::Block { top, bottom, .. } => (*top, *bottom) = (f(*top), f(*bottom)),
        }
    }

    /// The inclusive columns selected on absolute line `line` (a
    /// whole line ends at `usize::MAX`), `None` outside the selection.
    fn row_span(&self, line: usize) -> Option<(usize, usize)> {
        match *self {
            Selection::Lines { a, b, .. } => (line >= a && line <= b).then_some((0, usize::MAX)),
            Selection::Chars { anchor, head, .. } => {
                let ((first_line, first_col), (last_line, last_col)) = normalize_span(anchor, head);
                (line >= first_line && line <= last_line).then_some((
                    if line == first_line { first_col } else { 0 },
                    if line == last_line {
                        last_col
                    } else {
                        usize::MAX
                    },
                ))
            }
            Selection::Block {
                top,
                bottom,
                left,
                right,
                ..
            } => (line >= top && line <= bottom).then_some((left, right)),
        }
    }

    /// The pane the selection is in.
    pub(crate) fn pane(&self) -> u32 {
        match *self {
            Selection::Lines { pane, .. }
            | Selection::Chars { pane, .. }
            | Selection::Block { pane, .. } => pane,
        }
    }

    /// The first and last absolute line of the selection.
    fn rows(&self) -> (usize, usize) {
        match *self {
            Selection::Lines { a, b, .. } => (a, b),
            Selection::Chars { anchor, head, .. } => {
                let (first, last) = normalize_span(anchor, head);
                (first.0, last.0)
            }
            Selection::Block { top, bottom, .. } => (top, bottom),
        }
    }

    /// Whether the selection covers cell `(line, col)` of `pane` — the
    /// paint path's highlight test.
    pub(crate) fn covers(&self, pane: u32, line: usize, col: usize) -> bool {
        self.pane() == pane
            && self
                .row_span(line)
                .is_some_and(|(left, right)| col >= left && col <= right)
    }

    /// The selected text, the clipboard shape every copy shares: each
    /// line's selected columns, right-trimmed. Character and block rows are
    /// joined by newlines; a line selection ends every line with one. Outside
    /// block mode a soft-wrapped row joins the next with nothing between.
    /// `row` reads an absolute line.
    pub(crate) fn text(&self, row: impl Fn(usize) -> RowText) -> String {
        let (top, bottom) = self.rows();
        let mut text = String::new();
        for line in top..=bottom {
            if let Some((left, right)) = self.row_span(line) {
                let row = row(line);
                let joins = line < bottom && !matches!(self, Selection::Block { .. });
                if let Some(part) = joins.then(|| row.wrapped_slice(left, right)).flatten() {
                    text.push_str(&part);
                    continue;
                }
                text.push_str(row.slice(left, right).trim_end());
                if matches!(self, Selection::Lines { .. }) || line < bottom {
                    text.push('\n');
                }
            }
        }
        text
    }
}

/// The span's cells in reading order: the earlier cell first.
pub(crate) fn normalize_span(
    anchor: (usize, usize),
    head: (usize, usize),
) -> ((usize, usize), (usize, usize)) {
    if (anchor.0, anchor.1) <= (head.0, head.1) {
        (anchor, head)
    } else {
        (head, anchor)
    }
}
