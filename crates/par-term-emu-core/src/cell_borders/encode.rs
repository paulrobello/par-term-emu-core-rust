//! Encoder for `cell-border` DCS payloads: the reverse of
//! [`parse_cell_border`](crate::cell_borders::parse_cell_border).
//!
//! Every function is pure: bytes in, bytes out, no `Terminal` or grid
//! dependency. [`encode_pen_transition`] is the one a styled exporter or a
//! multiplexer's redraw calls: it writes the pen commands that take a
//! receiver's pen from one [`BorderSet`] to another and nothing else, in the
//! reference emitter's field order, so the parser round-trips them exactly
//! wherever the protocol can express the transition.
//!
//! # SGR 0 clears the pen
//!
//! SGR 0 (`CSI 0 m`, the parameterless `CSI m`, and a `0` anywhere in an SGR
//! parameter list) clears the whole pen, outside colour and radius included.
//! No other SGR parameter touches it, and no `cell-border` command clears an
//! outside colour or a radius. That one full reset has two consequences every
//! caller depends on:
//!
//! - Write a cell's SGR run before its pen commands, never after: the run
//!   starts with `ESC [ 0`, which wipes a pen sent before it.
//! - After any SGR 0 the pen is [`BorderSet::EMPTY`], so a caller that tracks
//!   the pen it last sent resets its tracking and sends the next bordered
//!   cell's pen from the empty set. A transition from the empty set is always
//!   exact; [`pen_transition_is_lossy`] names the one transition that is not,
//!   and emitting SGR 0 first turns it into one from the empty set.

use std::fmt::Write as _;

use super::{
    BorderChange, BorderColor, BorderJoints, BorderOutside, BorderSegments, BorderSet,
    BorderStroke, BorderStyle, CELL_BORDER_NAMESPACE,
};

/// `ESC P 1 + b`: the DCS opener with the protocol's version parameter,
/// intermediate and final byte.
const DCS_OPENER: &str = "\x1bP1+b";
/// `ESC \`: the 7-bit string terminator.
const ST: &str = "\x1b\\";

/// The `cell-border` DCS sequences that take a receiver's pen from `from` to
/// `to`: empty when the sets are equal.
///
/// Segments first, in the reference emitter's order. The segments `from` has
/// and `to` lacks are cleared, as `pen-clear;4095` when `to` has no stroke at
/// all and `pen-clear;<mask>` otherwise. Then the segments `to` has are
/// grouped by identical stroke (all six fields) and each group whose strokes
/// are not already exactly those segments' strokes in `from` is sent as one
/// `pen;<mask>;<width>;<colour>;<placement>;<layer>`, with `;style=<name>`
/// for a non-solid style and `;priority=<n>` for a non-zero priority.
///
/// Joints next, and only when the joints, the outside colour or the radius
/// differ: `pen-square;<mask>` for the joints that stop being rounded, then
/// `pen-round;<joints>` for `to`'s rounded joints when there are any, carrying
/// `;outside=<colour>` when `to` has one and `;radius=<n>` when `to` has a
/// non-zero radius. When `to` has no rounded joint but needs an outside
/// colour or a radius, both keys ride on the square command instead, since
/// every joint operation accepts them.
///
/// A segment with width 0 is absent, and absent segments are taken to hold
/// [`BorderStroke::EMPTY`], as every set the parser and the store produce
/// does. Field values outside the model's ranges (`width` past 64,
/// `priority` past 15) are written as they are; a conforming terminal then
/// ignores the command whole, the same as for any malformed command.
pub fn encode_pen_transition(from: BorderSet, to: BorderSet) -> String {
    let mut out = String::new();
    push_pen_transition(&mut out, from, to);
    out
}

/// Whether [`encode_pen_transition`] cannot make the transition exactly.
///
/// That is the case only when `from` has an outside colour or a non-zero
/// radius and `to` does not: no protocol command clears either, because a
/// joint operation without `outside` leaves the colour and `radius=0` is
/// ignored. After such a transition the receiver's pen has `to`'s strokes
/// and joints, `to`'s outside colour and radius where `to` has them, and
/// `from`'s where it does not. Every other transition is exact, and so is
/// every transition from [`BorderSet::EMPTY`].
///
/// SGR 0 clears the whole pen, outside colour and radius included. A caller
/// that meets a lossy transition emits SGR 0, re-sends whatever SGR state it
/// needs, and sends the transition from the empty set, which is exact at the
/// cost of one style run.
pub fn pen_transition_is_lossy(from: BorderSet, to: BorderSet) -> bool {
    (from.outside != BorderOutside::None && to.outside == BorderOutside::None)
        || (from.radius != 0 && to.radius == 0)
}

/// The sequences that clear a receiver's pen at the end of an export or a
/// redraw, in the reference emitter's forms: `pen-clear;4095` when `from` has
/// any stroke and `pen-square;255` when it has any rounded joint. Empty when
/// it has neither.
///
/// No `cell-border` command clears an outside colour or a radius, so those
/// survive this reset on the receiver. They are inert while no joint is
/// rounded, and the styled exports end every row that carried a pen with
/// SGR 0, which clears them too. A receiver that is replayed one export
/// after another therefore never carries an outside colour or a radius from
/// one export into the next, and an exporter run that tracks the pen it sent
/// may start every run from [`BorderSet::EMPTY`].
pub fn encode_pen_reset(from: BorderSet) -> String {
    let mut out = String::new();
    if !present(from).is_empty() {
        begin(&mut out, "pen-clear");
        let _ = write!(out, ";{}", BorderSegments::ALL.bits());
        end(&mut out);
    }
    if !from.joints.is_empty() {
        begin(&mut out, "pen-square");
        let _ = write!(out, ";{}", BorderJoints::from_bits_truncate(u8::MAX).bits());
        end(&mut out);
    }
    out
}

/// The rectangle command that applies `change` to every cell of the
/// `rows` by `cols` rectangle from the cursor: `set` and `clear` for a
/// segment change, `round` and `square` for a joint change. Cursor
/// positioning is the caller's job.
///
/// A `change` whose mask is empty selects nothing and is not representable;
/// the parser rejects it, as it rejects a `rows` or `cols` of 0, so a
/// conforming terminal ignores the command whole.
pub fn encode_paint(change: BorderChange, rows: u16, cols: u16) -> String {
    let mut out = String::new();
    match change {
        BorderChange::Segments { mask, stroke } => {
            begin(&mut out, if stroke.is_absent() { "clear" } else { "set" });
            let _ = write!(out, ";{}", mask.bits());
            if !stroke.is_absent() {
                push_stroke_fields(&mut out, stroke);
            }
        }
        BorderChange::Joints { mask, round, .. } => {
            begin(&mut out, if round { "round" } else { "square" });
            let _ = write!(out, ";{}", mask.bits());
        }
    }
    let _ = write!(out, ";{rows};{cols}");
    // The extension keys follow the positional fields on every operation.
    match change {
        BorderChange::Segments { stroke, .. } => push_stroke_keys(&mut out, stroke),
        BorderChange::Joints {
            outside, radius, ..
        } => {
            if let Some(outside) = outside {
                out.push_str(";outside=");
                push_outside(&mut out, outside);
            }
            if let Some(radius) = radius {
                let _ = write!(out, ";radius={radius}");
            }
        }
    }
    end(&mut out);
    out
}

/// The 1x1 rectangle commands that give an empty cell `set`: one `set` per
/// group of identical strokes, then the joint operation. Segments are set
/// in place and the cell starts empty, so nothing is cleared. An outside
/// colour and a radius ride on the joint operation; a set with neither a
/// rounded joint nor either of them sends nothing for its joints.
///
/// The one paint encoder both exporters run: the core's styled exporter
/// (`grid/export.rs`) and the attach client's repaint path call this, so
/// a wire-format change lands in one place (QA-001).
pub fn encode_set(set: BorderSet) -> String {
    let mut out = String::new();
    let mut painted = BorderSegments::empty();
    for (bit, &stroke) in set.strokes.iter().enumerate() {
        let own = BorderSegments::from_bits_truncate(1 << bit);
        if stroke.is_absent() || painted.contains(own) {
            continue;
        }
        let mask = set.strokes.iter().enumerate().fold(
            BorderSegments::empty(),
            |mask, (other, &candidate)| {
                if candidate == stroke {
                    mask | BorderSegments::from_bits_truncate(1 << other)
                } else {
                    mask
                }
            },
        );
        out.push_str(&encode_paint(BorderChange::Segments { mask, stroke }, 1, 1));
        painted |= mask;
    }
    let outside = (set.outside != BorderOutside::None).then_some(set.outside);
    let radius = (set.radius != 0).then_some(set.radius);
    if !set.joints.is_empty() || outside.is_some() || radius.is_some() {
        // With no rounded joint the square of everything is the carrier for
        // the outside colour and the radius, as it is for the pen.
        let round = !set.joints.is_empty();
        let mask = if round {
            set.joints
        } else {
            BorderJoints::from_bits_truncate(u8::MAX)
        };
        out.push_str(&encode_paint(
            BorderChange::Joints {
                mask,
                round,
                outside,
                radius,
            },
            1,
            1,
        ));
    }
    out
}

/// The right-edge segments a wide character's base cell drops on print.
const WIDE_BASE_DROPS: BorderSegments = BorderSegments::RIGHT;
/// The corner joints a wide character's base cell drops on print.
const WIDE_BASE_SQUARES: BorderJoints =
    BorderJoints::CORNER_TOP_RIGHT.union(BorderJoints::CORNER_BOTTOM_RIGHT);
/// The left-edge segments a wide character's spacer drops on print.
const WIDE_SPACER_DROPS: BorderSegments = BorderSegments::LEFT;
/// The corner joints a wide character's spacer drops on print.
const WIDE_SPACER_SQUARES: BorderJoints =
    BorderJoints::CORNER_TOP_LEFT.union(BorderJoints::CORNER_BOTTOM_LEFT);

/// `set` with the strokes of `drop` cleared and the joints in `square`
/// squared: one new value, so a caller interns the result once.
fn masked(set: BorderSet, drop: BorderSegments, square: BorderJoints) -> BorderSet {
    let mut set = set;
    set.set_stroke(drop, BorderStroke::EMPTY);
    set.joints = set.joints.difference(square);
    set
}

/// The sets a pen holding `set` needs before it commits: the set itself
/// and the two variants a wide character printed with it stores on its
/// cells — the terminal's print masking, in one place (QA-001). The
/// terminal's `BorderState::wide_variant_batch` and both exporters'
/// exactness checks are this function's callers.
pub fn wide_variants(set: BorderSet) -> [BorderSet; 3] {
    [
        set,
        masked(set, WIDE_BASE_DROPS, WIDE_BASE_SQUARES),
        masked(set, WIDE_SPACER_DROPS, WIDE_SPACER_SQUARES),
    ]
}

/// The pen that prints a wide character onto exactly `base` and `spacer`:
/// the two halves joined back, when the terminal's print masking
/// ([`wide_variants`]) splits it into those two again. `None` when no pen
/// does, which is any pair a rectangle painted onto one half alone: the
/// base's right edge and right corner joints and the spacer's left ones
/// never survive a print. The core exporter and the attach client both
/// route their exactness decision through this one check (QA-001).
pub fn exact_wide_pen(base: BorderSet, spacer: BorderSet) -> Option<BorderSet> {
    let pen = wide_pen(base, spacer);
    let [_, printed_base, printed_spacer] = wide_variants(pen);
    ((printed_base, printed_spacer) == (base, spacer)).then_some(pen)
}

/// The pen a wide character was printed with, rebuilt from the masked
/// variants its two cells carry: the base cell drops the right-edge segments
/// and the right corner joints, the spacer drops the left ones, and each
/// keeps the rest. An exporter sends this set and the replaying terminal
/// re-derives both halves by printing the character.
///
/// For independently painted halves this is only a candidate: it must
/// reproduce both sets after print masking, or the cells need rectangles.
pub fn wide_pen(base: BorderSet, spacer: BorderSet) -> BorderSet {
    let mut pen = base;
    for (slot, stroke) in pen.strokes.iter_mut().enumerate() {
        if BorderSegments::RIGHT.contains(segment(slot)) {
            *stroke = spacer.strokes[slot];
        }
    }
    let right_corners = BorderJoints::CORNER_TOP_RIGHT | BorderJoints::CORNER_BOTTOM_RIGHT;
    pen.joints = (base.joints - right_corners) | (spacer.joints & right_corners);
    pen
}

fn push_pen_transition(out: &mut String, from: BorderSet, to: BorderSet) {
    push_segments(out, from, to);
    push_joints(out, from, to);
}

fn push_segments(out: &mut String, from: BorderSet, to: BorderSet) {
    let from_present = present(from);
    let to_present = present(to);
    let gone = from_present - to_present;
    if !gone.is_empty() {
        begin(out, "pen-clear");
        let mask = if to_present.is_empty() {
            BorderSegments::ALL
        } else {
            gone
        };
        let _ = write!(out, ";{}", mask.bits());
        end(out);
    }
    for bit in 0..12 {
        if !to_present.contains(segment(bit)) {
            continue;
        }
        let stroke = to.strokes[bit];
        // Only the first segment of a stroke group sends it.
        let first = (0..bit)
            .all(|earlier| !to_present.contains(segment(earlier)) || to.strokes[earlier] != stroke);
        if !first {
            continue;
        }
        let mut mask = BorderSegments::empty();
        let mut unchanged = true;
        for other in bit..12 {
            if to_present.contains(segment(other)) && to.strokes[other] == stroke {
                mask |= segment(other);
                unchanged &= from.strokes[other] == stroke;
            }
        }
        if unchanged {
            continue;
        }
        begin(out, "pen");
        let _ = write!(out, ";{}", mask.bits());
        push_stroke_fields(out, stroke);
        push_stroke_keys(out, stroke);
        end(out);
    }
}

fn push_joints(out: &mut String, from: BorderSet, to: BorderSet) {
    if from.joints == to.joints && from.outside == to.outside && from.radius == to.radius {
        return;
    }
    let squared = from.joints - to.joints;
    if to.joints.is_empty() {
        if squared.is_empty() && to.outside == BorderOutside::None && to.radius == 0 {
            // Lossy: `from` has an outside colour or a radius `to` lacks,
            // and no command can take it off.
            return;
        }
        begin(out, "pen-square");
        let mask = if squared.is_empty() {
            BorderJoints::from_bits_truncate(u8::MAX)
        } else {
            squared
        };
        let _ = write!(out, ";{}", mask.bits());
        push_joint_keys(out, to);
        end(out);
        return;
    }
    if !squared.is_empty() {
        begin(out, "pen-square");
        let _ = write!(out, ";{}", squared.bits());
        end(out);
    }
    begin(out, "pen-round");
    let _ = write!(out, ";{}", to.joints.bits());
    push_joint_keys(out, to);
    end(out);
}

/// The `STROKE` positional fields `WIDTH;COLOR;PLACEMENT;LAYER`.
fn push_stroke_fields(out: &mut String, stroke: BorderStroke) {
    let _ = write!(out, ";{};", stroke.width);
    push_color(out, stroke.color);
    let _ = write!(
        out,
        ";{};{}",
        u8::from(stroke.centered),
        u8::from(stroke.above)
    );
}

/// The stroke keys `style` and `priority`, when not at their defaults.
fn push_stroke_keys(out: &mut String, stroke: BorderStroke) {
    if stroke.style != BorderStyle::Solid {
        let _ = write!(out, ";style={}", style_name(stroke.style));
    }
    if stroke.priority != 0 {
        let _ = write!(out, ";priority={}", stroke.priority);
    }
}

/// `outside` and `radius` from `set` when it has them.
fn push_joint_keys(out: &mut String, set: BorderSet) {
    if set.outside != BorderOutside::None {
        out.push_str(";outside=");
        push_outside(out, set.outside);
    }
    if set.radius != 0 {
        let _ = write!(out, ";radius={}", set.radius);
    }
}

/// A `COLOR` field: `fg`, `pN` or six lowercase hex digits.
fn push_color(out: &mut String, color: BorderColor) {
    match color {
        BorderColor::DefaultFg => out.push_str("fg"),
        BorderColor::Rgb(value) => {
            let _ = write!(out, "{value:06x}");
        }
        BorderColor::Palette(index) => {
            let _ = write!(out, "p{index}");
        }
    }
}

/// An `outside` value: `default`, `pN` or six lowercase hex digits.
fn push_outside(out: &mut String, outside: BorderOutside) {
    match outside {
        BorderOutside::DefaultBg => out.push_str("default"),
        BorderOutside::Rgb(value) => {
            let _ = write!(out, "{value:06x}");
        }
        BorderOutside::Palette(index) => {
            let _ = write!(out, "p{index}");
        }
        BorderOutside::None => {}
    }
}

fn style_name(style: BorderStyle) -> &'static str {
    match style {
        BorderStyle::Solid => "solid",
        BorderStyle::Double => "double",
        BorderStyle::Dashed => "dashed",
        BorderStyle::Dotted => "dotted",
    }
}

/// The segments of `set` that carry a stroke.
fn present(set: BorderSet) -> BorderSegments {
    let mut mask = BorderSegments::empty();
    for (bit, stroke) in set.strokes.iter().enumerate() {
        if !stroke.is_absent() {
            mask |= segment(bit);
        }
    }
    mask
}

/// The single-segment flag for `strokes[bit]`.
fn segment(bit: usize) -> BorderSegments {
    BorderSegments::from_bits_truncate(1 << bit)
}

/// Start one `cell-border` DCS carrying `op`.
fn begin(out: &mut String, op: &str) {
    out.push_str(DCS_OPENER);
    out.push_str(CELL_BORDER_NAMESPACE);
    out.push(';');
    out.push_str(op);
}

/// Terminate the DCS in progress.
fn end(out: &mut String) {
    out.push_str(ST);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cell_borders::{
        parse_cell_border, BorderStore, CellBorderCommand, MAX_CELL_BORDER_PAYLOAD_BYTES,
    };

    /// `ESC P 1 + b cell-border;<payload> ESC \`, built from character codes
    /// so an expectation's framing does not come from the encoder's constants.
    fn framed(payload: &str) -> String {
        let (esc, backslash) = (0x1b as char, 0x5c as char);
        format!("{esc}P1+bcell-border;{payload}{esc}{backslash}")
    }

    /// The reference emitter's `CellBorder::new` stroke: 1/16 of the cell,
    /// centred on the edge, above text.
    fn reference(color: BorderColor) -> BorderStroke {
        BorderStroke {
            width: 16,
            color,
            centered: true,
            above: true,
            ..BorderStroke::EMPTY
        }
    }

    fn outlined(mask: BorderSegments, stroke: BorderStroke) -> BorderSet {
        let mut set = BorderSet::EMPTY;
        set.set_stroke(mask, stroke);
        set
    }

    /// The reference test's `corner`: a double TOP and LEFT in palette 2,
    /// with the top-left joint rounded over the default background at 96.
    fn corner() -> BorderSet {
        let double = BorderStroke {
            style: BorderStyle::Double,
            ..reference(BorderColor::Palette(2))
        };
        let mut set = outlined(BorderSegments::TOP | BorderSegments::LEFT, double);
        set.joints = BorderJoints::CORNER_TOP_LEFT;
        set.outside = BorderOutside::DefaultBg;
        set.radius = 96;
        set
    }

    /// The payloads of every DCS in `encoded`, in order, each within the
    /// parser's length cap.
    fn payloads(encoded: &str) -> Vec<&[u8]> {
        encoded
            .split(DCS_OPENER)
            .skip(1)
            .map(|piece| {
                let payload = piece.strip_suffix(ST).expect("each DCS is terminated");
                assert!(payload.starts_with("cell-border;"), "{payload:?}");
                assert!(
                    payload.len() <= MAX_CELL_BORDER_PAYLOAD_BYTES,
                    "{payload:?}"
                );
                payload.as_bytes()
            })
            .collect()
    }

    /// Feed `encoded` to the parser and the store, as a receiver's pen would.
    fn decode_pen(from: BorderSet, encoded: &str) -> BorderSet {
        let mut store = BorderStore::new();
        let mut id = store.intern(from).unwrap();
        for payload in payloads(encoded) {
            match parse_cell_border(payload) {
                Some(CellBorderCommand::Pen(change)) => id = store.apply(id, change).unwrap(),
                other => panic!("expected a pen command for {payload:?}, got {other:?}"),
            }
        }
        store.get(id)
    }

    /// The encoder's contract for one transition: the parser and store take
    /// `from` to exactly `to`, unless the transition is lossy, in which case
    /// only the outside colour and the radius stay behind. From the empty set
    /// the same target is always exact, which is the route the styled
    /// exporter takes after an SGR 0.
    fn assert_contract(from: BorderSet, to: BorderSet) {
        let encoded = encode_pen_transition(from, to);
        let decoded = decode_pen(from, &encoded);
        if pen_transition_is_lossy(from, to) {
            assert_eq!(decoded.strokes, to.strokes, "{encoded:?}");
            assert_eq!(decoded.joints, to.joints, "{encoded:?}");
            assert_eq!(
                decoded.outside,
                if to.outside == BorderOutside::None {
                    from.outside
                } else {
                    to.outside
                },
                "{encoded:?}"
            );
            assert_eq!(
                decoded.radius,
                if to.radius == 0 {
                    from.radius
                } else {
                    to.radius
                },
                "{encoded:?}"
            );
        } else {
            assert_eq!(decoded, to, "{from:?} -> {to:?}: {encoded:?}");
        }
        let from_empty = encode_pen_transition(BorderSet::EMPTY, to);
        assert_eq!(decode_pen(BorderSet::EMPTY, &from_empty), to, "{to:?}");
    }

    /// The reference backend's `draw_sets_and_clears_border_pen`.
    #[test]
    fn reference_emitter_pen_strings_byte_for_byte() {
        let red = reference(BorderColor::Rgb(0xff_0010));
        let a = outlined(BorderSegments::TOP, red);
        let b = a;
        let c = outlined(BorderSegments::TOP, BorderStroke { priority: 1, ..red });
        let d = BorderSet::EMPTY;
        assert_eq!(encode_pen_transition(d, a), framed("pen;3;16;ff0010;1;1"));
        assert_eq!(encode_pen_transition(a, b), "");
        assert_eq!(
            encode_pen_transition(b, c),
            framed("pen;3;16;ff0010;1;1;priority=1")
        );
        assert_eq!(encode_pen_transition(c, d), framed("pen-clear;4095"));
    }

    /// The reference backend's `draw_sends_border_style_and_joints`, plus the
    /// end-of-draw reset it emits once.
    #[test]
    fn reference_emitter_style_and_joints_byte_for_byte() {
        let corner = corner();
        assert_eq!(
            encode_pen_transition(BorderSet::EMPTY, corner),
            framed("pen;195;16;p2;1;1;style=double")
                + &framed("pen-round;1;outside=default;radius=96")
        );
        // The second cell keeps TOP and the joints: only LEFT goes.
        let mut edge = corner;
        edge.set_stroke(BorderSegments::LEFT, BorderStroke::EMPTY);
        assert_eq!(encode_pen_transition(corner, edge), framed("pen-clear;192"));
        assert_eq!(
            encode_pen_reset(edge),
            framed("pen-clear;4095") + &framed("pen-square;255")
        );
    }

    #[test]
    fn equal_sets_produce_nothing() {
        let mut rounded = outlined(BorderSegments::ALL, reference(BorderColor::DefaultFg));
        rounded.joints = BorderJoints::CORNERS;
        rounded.outside = BorderOutside::Palette(3);
        rounded.radius = 128;
        for set in [BorderSet::EMPTY, corner(), rounded] {
            assert_eq!(encode_pen_transition(set, set), "");
        }
    }

    #[test]
    fn distinct_strokes_group_and_unchanged_groups_are_skipped() {
        let red = reference(BorderColor::Rgb(0xff_0000));
        let blue = BorderStroke {
            width: 8,
            color: BorderColor::Rgb(0x0000ff),
            above: false,
            ..reference(BorderColor::DefaultFg)
        };
        let mut to = outlined(BorderSegments::TOP, red);
        to.set_stroke(BorderSegments::LEFT, blue);
        assert_eq!(
            encode_pen_transition(BorderSet::EMPTY, to),
            framed("pen;3;16;ff0000;1;1") + &framed("pen;192;8;0000ff;1;0")
        );
        // TOP already right: only LEFT is sent.
        assert_eq!(
            encode_pen_transition(outlined(BorderSegments::TOP, red), to),
            framed("pen;192;8;0000ff;1;0")
        );
        // TOP carries another stroke: both groups are sent, nothing cleared.
        assert_eq!(
            encode_pen_transition(outlined(BorderSegments::TOP, blue), to),
            framed("pen;3;16;ff0000;1;1") + &framed("pen;192;8;0000ff;1;0")
        );
        // LEFT goes: a partial clear and no pen.
        assert_eq!(
            encode_pen_transition(
                outlined(BorderSegments::LEFT | BorderSegments::TOP, blue),
                outlined(BorderSegments::TOP, blue)
            ),
            framed("pen-clear;192")
        );
        // Same segments, another stroke: the full mask.
        assert_eq!(
            encode_pen_transition(
                outlined(BorderSegments::TOP, blue),
                outlined(BorderSegments::TOP, red)
            ),
            framed("pen;3;16;ff0000;1;1")
        );
    }

    #[test]
    fn style_and_priority_suffixes_follow_the_positional_fields() {
        let dotted = BorderStroke {
            style: BorderStyle::Dotted,
            priority: 3,
            centered: false,
            above: false,
            ..reference(BorderColor::DefaultFg)
        };
        let all = BorderSegments::ALL;
        assert_eq!(
            encode_pen_transition(BorderSet::EMPTY, outlined(all, dotted)),
            framed("pen;4095;16;fg;0;0;style=dotted;priority=3")
        );
        let solid = BorderStroke {
            style: BorderStyle::Solid,
            ..dotted
        };
        assert_eq!(
            encode_pen_transition(BorderSet::EMPTY, outlined(all, solid)),
            framed("pen;4095;16;fg;0;0;priority=3")
        );
        let plain = BorderStroke {
            priority: 0,
            ..dotted
        };
        assert_eq!(
            encode_pen_transition(BorderSet::EMPTY, outlined(all, plain)),
            framed("pen;4095;16;fg;0;0;style=dotted")
        );
    }

    #[test]
    fn joints_change_only_when_joints_outside_or_radius_differ() {
        let lined = outlined(BorderSegments::TOP, reference(BorderColor::DefaultFg));
        let mut rounded = lined;
        rounded.joints = BorderJoints::CORNERS;
        rounded.outside = BorderOutside::Rgb(0x1a_2b3c);
        rounded.radius = 64;
        assert_eq!(
            encode_pen_transition(lined, rounded),
            framed("pen-round;15;outside=1a2b3c;radius=64")
        );
        // Same joints, a new outside colour and radius: re-rounding carries them.
        let mut recoloured = rounded;
        recoloured.outside = BorderOutside::Palette(7);
        recoloured.radius = 128;
        assert_eq!(
            encode_pen_transition(rounded, recoloured),
            framed("pen-round;15;outside=p7;radius=128")
        );
        // Some joints squared; the surviving joint is re-rounded, as the
        // reference emitter does, carrying the outside colour and radius.
        let mut fork = rounded;
        fork.joints = BorderJoints::CORNER_TOP_LEFT;
        assert_eq!(
            encode_pen_transition(rounded, fork),
            framed("pen-square;14") + &framed("pen-round;1;outside=1a2b3c;radius=64")
        );
        // No rounded joint left, with an outside colour and a radius to set:
        // they ride on the square command.
        let mut square_fill = lined;
        square_fill.outside = BorderOutside::DefaultBg;
        square_fill.radius = 96;
        assert_eq!(
            encode_pen_transition(rounded, square_fill),
            framed("pen-square;15;outside=default;radius=96")
        );
        // Squared joints and nothing to set: the plain square.
        assert_eq!(
            encode_pen_transition(rounded, lined),
            framed("pen-square;15")
        );
        // Only the radius moves on a set with no rounded joint at all; the
        // carrier is a square of everything, and it re-sends the outside.
        let mut outside = BorderSet::EMPTY;
        outside.outside = BorderOutside::Rgb(0xff_0000);
        let mut both = outside;
        both.radius = 96;
        assert_eq!(
            encode_pen_transition(outside, both),
            framed("pen-square;255;outside=ff0000;radius=96")
        );
        // Joints alone, with no outside colour and no radius: square the
        // three that go, re-round the one that stays, no keys.
        let mut corners = BorderSet::EMPTY;
        corners.joints = BorderJoints::CORNERS;
        let mut one = corners;
        one.joints = BorderJoints::CORNER_TOP_LEFT;
        assert_eq!(
            encode_pen_transition(corners, one),
            framed("pen-square;14") + &framed("pen-round;1")
        );
    }

    #[test]
    fn lossy_is_only_losing_an_outside_colour_or_a_radius() {
        let mut outside = BorderSet::EMPTY;
        outside.outside = BorderOutside::Rgb(0xff_0000);
        let mut radius = BorderSet::EMPTY;
        radius.radius = 96;
        let mut both = outside;
        both.radius = 96;
        for (from, to) in [
            (outside, BorderSet::EMPTY),
            (radius, BorderSet::EMPTY),
            (outside, radius),
            (radius, outside),
            (both, outside),
            (both, radius),
        ] {
            assert!(pen_transition_is_lossy(from, to), "{from:?} -> {to:?}");
        }
        for (from, to) in [
            (BorderSet::EMPTY, BorderSet::EMPTY),
            (BorderSet::EMPTY, outside),
            (BorderSet::EMPTY, radius),
            (BorderSet::EMPTY, both),
            (outside, both),
            (radius, both),
            (both, both),
        ] {
            assert!(!pen_transition_is_lossy(from, to), "{from:?} -> {to:?}");
        }
    }

    #[test]
    fn pen_reset_uses_the_reference_forms() {
        let red = reference(BorderColor::DefaultFg);
        assert_eq!(encode_pen_reset(BorderSet::EMPTY), "");
        assert_eq!(
            encode_pen_reset(outlined(BorderSegments::TOP_LEFT, red)),
            framed("pen-clear;4095")
        );
        let mut joints_only = BorderSet::EMPTY;
        joints_only.joints = BorderJoints::CORNER_TOP_LEFT;
        assert_eq!(encode_pen_reset(joints_only), framed("pen-square;255"));
        assert_eq!(
            encode_pen_reset(corner()),
            framed("pen-clear;4095") + &framed("pen-square;255")
        );
        // Outside colour and radius have no DCS clear: SGR 0 is the only one.
        let mut fill_only = BorderSet::EMPTY;
        fill_only.outside = BorderOutside::DefaultBg;
        fill_only.radius = 96;
        assert_eq!(encode_pen_reset(fill_only), "");
        // What the reset sends does clear the strokes and the joints.
        let mut after = decode_pen(corner(), &encode_pen_reset(corner()));
        assert_eq!(after.strokes, BorderSet::EMPTY.strokes);
        assert_eq!(after.joints, BorderJoints::empty());
        // ...and leaves the outside colour and the radius, as documented.
        assert_eq!(after.outside, BorderOutside::DefaultBg);
        assert_eq!(after.radius, 96);
        let _ = &mut after;
    }

    struct Xorshift(u64);

    impl Xorshift {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn below(&mut self, n: u64) -> usize {
            (self.next() % n) as usize
        }
    }

    /// A canonical set: absent segments hold `EMPTY` and every value is in
    /// range, as the parser and the store produce.
    fn random_set(rng: &mut Xorshift) -> BorderSet {
        let strokes = [
            reference(BorderColor::Rgb(0xff_0010)),
            BorderStroke {
                width: 64,
                color: BorderColor::Palette(255),
                style: BorderStyle::Dashed,
                priority: 15,
                ..reference(BorderColor::DefaultFg)
            },
            BorderStroke {
                width: 1,
                color: BorderColor::Rgb(0x0000_0001),
                centered: false,
                above: false,
                style: BorderStyle::Dotted,
                ..reference(BorderColor::DefaultFg)
            },
        ];
        let mut set = BorderSet::EMPTY;
        for stroke in &mut set.strokes {
            if rng.below(3) == 0 {
                *stroke = strokes[rng.below(strokes.len() as u64)];
            }
        }
        set.joints = BorderJoints::from_bits_truncate(rng.below(256) as u8);
        set.outside = [
            BorderOutside::None,
            BorderOutside::Rgb(0x1a_2b3c),
            BorderOutside::Palette(9),
            BorderOutside::DefaultBg,
        ][rng.below(4)];
        set.radius = [0, 0, 64, 96, 256][rng.below(5)];
        set
    }

    #[test]
    fn decode_oracle_holds_over_hand_picked_and_random_pairs() {
        let lined = outlined(BorderSegments::TOP, reference(BorderColor::DefaultFg));
        let mut rounded = lined;
        rounded.joints = BorderJoints::CORNERS;
        rounded.outside = BorderOutside::Rgb(0x1a_2b3c);
        rounded.radius = 64;
        let mut outside = BorderSet::EMPTY;
        outside.outside = BorderOutside::DefaultBg;
        let mut radius = BorderSet::EMPTY;
        radius.radius = 96;
        let mut both = outside;
        both.radius = 96;
        for (from, to) in [
            (BorderSet::EMPTY, BorderSet::EMPTY),
            (BorderSet::EMPTY, corner()),
            (corner(), lined),
            (lined, BorderSet::EMPTY),
            (rounded, lined),
            (lined, rounded),
            (outside, both),
            (both, outside),
            (both, radius),
            (radius, BorderSet::EMPTY),
            (radius, outside),
        ] {
            assert_contract(from, to);
        }
        let mut rng = Xorshift(0x9e37_79b9_7f4a_7c15);
        for _ in 0..5000 {
            let (from, to) = (random_set(&mut rng), random_set(&mut rng));
            assert_contract(from, to);
        }
    }

    #[test]
    fn encode_paint_round_trips_every_operation_through_the_parser() {
        let stroke = reference(BorderColor::Rgb(0x80_c5b7));
        let dotted = BorderStroke {
            style: BorderStyle::Dotted,
            priority: 3,
            centered: false,
            above: false,
            ..stroke
        };
        let cases = [
            BorderChange::Segments {
                mask: BorderSegments::TOP,
                stroke,
            },
            BorderChange::Segments {
                mask: BorderSegments::LEFT,
                stroke: dotted,
            },
            BorderChange::Segments {
                mask: BorderSegments::ALL,
                stroke: BorderStroke::EMPTY,
            },
            BorderChange::Joints {
                mask: BorderJoints::CORNERS,
                round: true,
                outside: Some(BorderOutside::Rgb(0x1a_2b3c)),
                radius: Some(96),
            },
            BorderChange::Joints {
                mask: BorderJoints::from_bits_truncate(255),
                round: false,
                outside: None,
                radius: None,
            },
        ];
        for change in cases {
            for (rows, cols) in [(1, 1), (2, 3), (u16::MAX, u16::MAX)] {
                let encoded = encode_paint(change, rows, cols);
                let payloads = payloads(&encoded);
                assert_eq!(payloads.len(), 1, "{encoded:?}");
                assert_eq!(
                    parse_cell_border(payloads[0]),
                    Some(CellBorderCommand::Paint { change, rows, cols })
                );
            }
        }
        assert_eq!(
            encode_paint(cases[0], 2, 20),
            framed("set;3;16;80c5b7;1;1;2;20")
        );
        // The keys follow ROWS;COLS, as the grammar places them.
        assert_eq!(
            encode_paint(cases[1], 2, 20),
            framed("set;192;16;80c5b7;0;0;2;20;style=dotted;priority=3")
        );
        assert_eq!(encode_paint(cases[2], 1, 1), framed("clear;4095;1;1"));
        assert_eq!(
            encode_paint(cases[3], 3, 2),
            framed("round;15;3;2;outside=1a2b3c;radius=96")
        );
        assert_eq!(encode_paint(cases[4], 1, 1), framed("square;255;1;1"));
    }

    /// QA-001: the paint encoder the core exporter and the attach client
    /// share — one `set` per stroke group, then the joint operation, in
    /// the byte shapes both call sites emitted while each carried its own
    /// copy of the function.
    #[test]
    fn encode_set_paints_one_cell_per_stroke_group_then_the_joints() {
        assert_eq!(
            encode_set(corner()),
            framed("set;195;16;p2;1;1;1;1;style=double")
                + &framed("round;1;1;1;outside=default;radius=96")
        );
        assert_eq!(encode_set(BorderSet::EMPTY), "");
    }

    /// QA-001: the exactness check both exporters run, against the print
    /// masking it must agree with: an exact pair round-trips, a pair a
    /// rectangle painted onto one half does not.
    #[test]
    fn exact_wide_pen_accepts_print_pairs_and_refuses_half_painted_ones() {
        let top = outlined(BorderSegments::TOP, reference(BorderColor::DefaultFg));
        // A print pair: the pen's variants, exact by construction.
        let [pen, base, spacer] = wide_variants(top);
        assert_eq!(exact_wide_pen(base, spacer), Some(pen));
        // A rectangle painted the base's right edge alone: no pen prints
        // that pair.
        let mut right_handed = base;
        right_handed.set_stroke(BorderSegments::RIGHT_TOP, reference(BorderColor::DefaultFg));
        assert_eq!(exact_wide_pen(right_handed, spacer), None);
    }

    #[test]
    fn wide_pen_rebuilds_the_pen_from_both_halves() {
        let right_corners = BorderJoints::CORNER_TOP_RIGHT.union(BorderJoints::CORNER_BOTTOM_RIGHT);
        let left_corners = BorderJoints::CORNER_TOP_LEFT.union(BorderJoints::CORNER_BOTTOM_LEFT);
        let mut pen = outlined(
            BorderSegments::OUTLINE | BorderSegments::HORIZONTAL | BorderSegments::VERTICAL,
            reference(BorderColor::Rgb(0xff_0010)),
        );
        pen.joints = BorderJoints::from_bits_truncate(255);
        pen.outside = BorderOutside::Palette(4);
        pen.radius = 96;
        // The terminal's split: the base drops RIGHT and the right corner
        // joints, the spacer LEFT and the left corner joints.
        let mut base = pen;
        base.set_stroke(BorderSegments::RIGHT, BorderStroke::EMPTY);
        base.joints -= right_corners;
        let mut spacer = pen;
        spacer.set_stroke(BorderSegments::LEFT, BorderStroke::EMPTY);
        spacer.joints -= left_corners;
        assert_ne!(base, spacer);
        assert_eq!(wide_pen(base, spacer), pen);
        // A pen with no outer edge is its own base and its own spacer.
        let centre = outlined(
            BorderSegments::HORIZONTAL,
            reference(BorderColor::DefaultFg),
        );
        assert_eq!(wide_pen(centre, centre), centre);
    }
}
