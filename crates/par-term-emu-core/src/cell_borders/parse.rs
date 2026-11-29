//! Parser for `cell-border` DCS payloads.
//!
//! [`parse_cell_border`] is a pure function from the DCS body to a
//! [`CellBorderCommand`]. The DCS framing (parameter, intermediate and final
//! byte) belongs to whatever calls this; the module sees only the body
//! between `ESC P 1 + b` and `ST`, and enforces the 256-byte cap on it.
//!
//! Every rule here is strict, as the spec requires: fields are split on `;`
//! with no whitespace anywhere, decimal fields are ASCII digits in range,
//! and anything malformed makes the whole command `None`, so a terminal never
//! applies part of one. The one lenient area is the `key=value` extension
//! fields: unknown keys, and unknown or out-of-range values of known keys,
//! are ignored without rejecting the command, and a repeated key's last
//! valid value wins.

use super::{
    BorderChange, BorderColor, BorderJoints, BorderOutside, BorderSegments, BorderStroke,
    BorderStyle, CellBorderCommand, CELL_BORDER_NAMESPACE, MAX_CELL_BORDER_PAYLOAD_BYTES,
};

/// The payload split into `;`-separated fields.
type Fields<'a> = std::slice::Split<'a, u8, fn(&u8) -> bool>;

fn is_field_separator(byte: &u8) -> bool {
    *byte == b';'
}

/// Parse the body of a `cell-border` DCS: the bytes between `ESC P 1 + b`
/// and `ST`, which start with the literal `cell-border;`.
///
/// Returns `None` when the whole command must be ignored: a payload over
/// [`MAX_CELL_BORDER_PAYLOAD_BYTES`], a wrong namespace, an unknown operation,
/// a missing or extra positional field, an out-of-range value, or a malformed
/// extension field.
pub fn parse_cell_border(payload: &[u8]) -> Option<CellBorderCommand> {
    if payload.len() > MAX_CELL_BORDER_PAYLOAD_BYTES {
        return None;
    }
    let mut fields: Fields<'_> = payload.split(is_field_separator);
    if fields.next()? != CELL_BORDER_NAMESPACE.as_bytes() {
        return None;
    }
    let op = std::str::from_utf8(fields.next()?).ok()?;
    match op {
        "q" => {
            require_end(&mut fields)?;
            Some(CellBorderCommand::Query)
        }
        "pen" => {
            let mask = parse_mask(&mut fields)?;
            let mut stroke = parse_stroke(&mut fields)?;
            parse_stroke_extensions(&mut fields, &mut stroke)?;
            Some(CellBorderCommand::Pen(BorderChange::Segments {
                mask,
                stroke,
            }))
        }
        "pen-clear" => {
            let mask = parse_mask(&mut fields)?;
            require_end(&mut fields)?;
            Some(CellBorderCommand::Pen(BorderChange::Segments {
                mask,
                stroke: BorderStroke::EMPTY,
            }))
        }
        "pen-round" | "pen-square" => {
            let mask = parse_joints(&mut fields)?;
            let (outside, radius) = parse_joint_extensions(&mut fields)?;
            Some(CellBorderCommand::Pen(BorderChange::Joints {
                mask,
                round: op == "pen-round",
                outside,
                radius,
            }))
        }
        "set" => {
            let mask = parse_mask(&mut fields)?;
            let mut stroke = parse_stroke(&mut fields)?;
            let (rows, cols) = parse_size(&mut fields)?;
            parse_stroke_extensions(&mut fields, &mut stroke)?;
            Some(CellBorderCommand::Paint {
                change: BorderChange::Segments { mask, stroke },
                rows,
                cols,
            })
        }
        "clear" => {
            let mask = parse_mask(&mut fields)?;
            let (rows, cols) = parse_size(&mut fields)?;
            require_end(&mut fields)?;
            Some(CellBorderCommand::Paint {
                change: BorderChange::Segments {
                    mask,
                    stroke: BorderStroke::EMPTY,
                },
                rows,
                cols,
            })
        }
        "round" | "square" => {
            let mask = parse_joints(&mut fields)?;
            let (rows, cols) = parse_size(&mut fields)?;
            let (outside, radius) = parse_joint_extensions(&mut fields)?;
            Some(CellBorderCommand::Paint {
                change: BorderChange::Joints {
                    mask,
                    round: op == "round",
                    outside,
                    radius,
                },
                rows,
                cols,
            })
        }
        _ => None,
    }
}

/// A decimal field in `0..=max`: ASCII digits only, no sign, leading zeros
/// allowed. A long digit run overflows and is rejected.
fn decimal(field: &[u8], max: u16) -> Option<u16> {
    if field.is_empty() {
        return None;
    }
    let mut value: u16 = 0;
    for byte in field {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(u16::from(byte - b'0'))?;
    }
    (value <= max).then_some(value)
}

/// Exactly six hex digits, either case.
fn hex6(field: &[u8]) -> Option<u32> {
    if field.len() != 6 {
        return None;
    }
    let mut value = 0u32;
    for byte in field {
        value = (value << 4) | (*byte as char).to_digit(16)?;
    }
    Some(value)
}

/// `fg`, `pN` with N in 0..=255, or six hex digits.
fn parse_color(field: &[u8]) -> Option<BorderColor> {
    if field == b"fg" {
        return Some(BorderColor::DefaultFg);
    }
    if field.len() > 1 && field[0] == b'p' {
        return Some(BorderColor::Palette(
            u8::try_from(decimal(&field[1..], 255)?).ok()?,
        ));
    }
    hex6(field).map(BorderColor::Rgb)
}

/// The four positional stroke fields `WIDTH;COLOR;PLACEMENT;LAYER`.
fn parse_stroke(fields: &mut Fields<'_>) -> Option<BorderStroke> {
    let width = decimal(fields.next()?, 64)?;
    if width == 0 {
        return None;
    }
    let color = parse_color(fields.next()?)?;
    let placement = decimal(fields.next()?, 1)?;
    let layer = decimal(fields.next()?, 1)?;
    Some(BorderStroke {
        width: width as u8,
        color,
        centered: placement == 1,
        above: layer == 1,
        ..BorderStroke::EMPTY
    })
}

fn style_from_name(value: &[u8]) -> Option<BorderStyle> {
    if value == b"solid" {
        Some(BorderStyle::Solid)
    } else if value == b"double" {
        Some(BorderStyle::Double)
    } else if value == b"dashed" {
        Some(BorderStyle::Dashed)
    } else if value == b"dotted" {
        Some(BorderStyle::Dotted)
    } else {
        None
    }
}

/// Visit every remaining field as a `key=value` extension. A field without
/// `=`, an empty key or value, or a character outside `[a-z-]` in the key or
/// `[a-z0-9-]` in the value makes the command malformed (`None`).
fn for_each_extension(fields: &mut Fields<'_>, mut visit: impl FnMut(&[u8], &[u8])) -> Option<()> {
    for field in fields {
        let eq = field.iter().position(|&byte| byte == b'=')?;
        let (key, value) = (&field[..eq], &field[eq + 1..]);
        if key.is_empty() || value.is_empty() {
            return None;
        }
        if !key
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || *byte == b'-')
        {
            return None;
        }
        if !value
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
        {
            return None;
        }
        visit(key, value);
    }
    Some(())
}

/// The stroke keys `priority` and `style`. Unknown keys, and unknown or
/// out-of-range values of known keys, are ignored; the last valid value of a
/// repeated key wins.
fn parse_stroke_extensions(fields: &mut Fields<'_>, stroke: &mut BorderStroke) -> Option<()> {
    for_each_extension(fields, |key, value| {
        if key == b"priority" {
            if let Some(priority) = decimal(value, 15) {
                stroke.priority = priority as u8;
            }
        } else if key == b"style" {
            if let Some(style) = style_from_name(value) {
                stroke.style = style;
            }
        }
    })
}

/// The joint keys `outside` and `radius`, under the same rules. `radius=0`
/// and values past 256 leave the radius unset.
fn parse_joint_extensions(fields: &mut Fields<'_>) -> Option<(Option<BorderOutside>, Option<u16>)> {
    let mut outside = None;
    let mut radius = None;
    for_each_extension(fields, |key, value| {
        if key == b"outside" {
            if let Some(color) = parse_outside(value) {
                outside = Some(color);
            }
        } else if key == b"radius" {
            if let Some(value) = decimal(value, 256).filter(|value| *value != 0) {
                radius = Some(value);
            }
        }
    })?;
    Some((outside, radius))
}

/// `default`, `pN` with N in 0..=255, or six lowercase hex digits (the
/// extension value charset has already excluded uppercase).
fn parse_outside(value: &[u8]) -> Option<BorderOutside> {
    if value == b"default" {
        return Some(BorderOutside::DefaultBg);
    }
    if value.len() > 1 && value[0] == b'p' {
        return Some(BorderOutside::Palette(
            u8::try_from(decimal(&value[1..], 255)?).ok()?,
        ));
    }
    hex6(value).map(BorderOutside::Rgb)
}

/// A non-zero value, since a mask of 0 selects nothing and is malformed.
fn non_zero(value: u16) -> Option<u16> {
    (value != 0).then_some(value)
}

/// `MASK` in 1..=4095.
fn parse_mask(fields: &mut Fields<'_>) -> Option<BorderSegments> {
    non_zero(decimal(fields.next()?, 4095)?).and_then(BorderSegments::from_bits)
}

/// `JOINTS` in 1..=255.
fn parse_joints(fields: &mut Fields<'_>) -> Option<BorderJoints> {
    non_zero(decimal(fields.next()?, 255)?)
        .and_then(|value| u8::try_from(value).ok())
        .and_then(BorderJoints::from_bits)
}

/// `ROWS;COLS`, each in 1..=65535.
fn parse_size(fields: &mut Fields<'_>) -> Option<(u16, u16)> {
    let rows = decimal(fields.next()?, u16::MAX)?;
    let cols = decimal(fields.next()?, u16::MAX)?;
    (rows != 0 && cols != 0).then_some((rows, cols))
}

/// The operation takes no extension fields: reject anything that is left.
fn require_end(fields: &mut Fields<'_>) -> Option<()> {
    fields.next().is_none().then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cell_borders::{BorderSet, BorderStore};

    fn expect_pen(payload: &[u8]) -> BorderChange {
        match parse_cell_border(payload) {
            Some(CellBorderCommand::Pen(change)) => change,
            other => panic!("expected a pen change for {payload:?}, got {other:?}"),
        }
    }

    fn expect_paint(payload: &[u8]) -> (BorderChange, u16, u16) {
        match parse_cell_border(payload) {
            Some(CellBorderCommand::Paint { change, rows, cols }) => (change, rows, cols),
            other => panic!("expected a rectangle change for {payload:?}, got {other:?}"),
        }
    }

    fn as_segments(change: &BorderChange) -> (BorderSegments, BorderStroke) {
        match change {
            BorderChange::Segments { mask, stroke } => (*mask, *stroke),
            other => panic!("expected a segment change, got {other:?}"),
        }
    }

    #[allow(clippy::type_complexity)]
    fn as_joints(
        change: &BorderChange,
    ) -> (BorderJoints, bool, Option<BorderOutside>, Option<u16>) {
        match change {
            BorderChange::Joints {
                mask,
                round,
                outside,
                radius,
            } => (*mask, *round, *outside, *radius),
            other => panic!("expected a joint change, got {other:?}"),
        }
    }

    fn paint_joints(payload: &[u8]) -> (BorderJoints, bool, Option<BorderOutside>, Option<u16>) {
        as_joints(&expect_paint(payload).0)
    }

    fn pen_joints(payload: &[u8]) -> (BorderJoints, bool, Option<BorderOutside>, Option<u16>) {
        as_joints(&expect_pen(payload))
    }

    /// A valid pen command padded with ignored `k=0…0` extensions to exactly
    /// `target` bytes.
    fn padded_pen(target: usize) -> Vec<u8> {
        let mut payload = b"cell-border;pen;3;16;fg;0;1".to_vec();
        assert!(target >= payload.len() + 4, "no room for a padding field");
        payload.extend_from_slice(b";k=");
        payload.extend(std::iter::repeat_n(b'0', target - payload.len()));
        assert_eq!(payload.len(), target);
        payload
    }

    #[test]
    fn parse_and_independent_half_segments() {
        let (change, rows, cols) = expect_paint(b"cell-border;set;3;16;80c5b7;0;1;1;20");
        let (mask, stroke) = as_segments(&change);
        assert_eq!(mask.bits(), 3);
        assert_eq!(stroke.color, BorderColor::Rgb(0x80_c5b7));
        assert_eq!(stroke.width, 16);
        assert!(!stroke.centered);
        assert!(stroke.above);
        assert_eq!(stroke.priority, 0);
        assert_eq!(stroke.style, BorderStyle::Solid);
        assert_eq!((rows, cols), (1, 20));

        let mut store = BorderStore::new();
        let full = store.apply(0, change).unwrap();
        let half = store
            .apply(
                full,
                BorderChange::Segments {
                    mask: BorderSegments::TOP_LEFT,
                    stroke: BorderStroke::EMPTY,
                },
            )
            .unwrap();
        assert_ne!(full, half);
        assert!(store.get(half).stroke(BorderSegments::TOP_LEFT).is_absent());
        assert_eq!(store.get(half).stroke(BorderSegments::TOP_RIGHT), stroke);
        assert_eq!(store.intern(store.get(full)), Ok(full));
        assert_eq!(store.intern(BorderSet::EMPTY), Ok(0));

        for bad in [
            "cell-border;set;3;0;80c5b7;0;1;1;20",
            "cell-border;clear;4096;1;1",
            "cell-border;clear;1;0;1",
            "cell-border;clear;+1;1;1",
            "cell-border;q;extra",
            "cell-border;set;1;16;xxxxxx;0;1;1;1",
            "cell-border;set;1;16;p256;0;1;1;1",
            "cell-border;pen;1;16;fg;0;1;Style=double",
            "cell-border;pen;1;16;fg;0;1;style",
            "cell-border;pen-clear;1;1",
            "cell-border;round;1;1",
            "cell-border;round;256;1;1",
            "cell-border;round;0;1;1",
            "cell-border;pen-round;0",
            "cell-border;pen-square;1;1",
            "cell-border;square;1;1;0",
            "cell-border;pen-round;1;outside",
            "cell-border;pen-round;1;outside=FF0000",
            "cell-border;round;1;1;1;outside=",
            "ghostty-border;q",
        ] {
            assert_eq!(parse_cell_border(bad.as_bytes()), None, "accepted {bad:?}");
        }
    }

    #[test]
    fn parse_styles_and_joint_operations() {
        let style_of = |payload: &[u8]| as_segments(&expect_pen(payload)).1.style;
        assert_eq!(
            style_of(b"cell-border;pen;3;16;fg;0;1;style=double"),
            BorderStyle::Double
        );
        let (change, _, _) = expect_paint(b"cell-border;set;3;16;fg;0;1;1;1;style=dotted");
        assert_eq!(as_segments(&change).1.style, BorderStyle::Dotted);
        assert_eq!(
            style_of(b"cell-border;pen;3;16;fg;0;1;priority=2;style=dashed"),
            BorderStyle::Dashed
        );
        // An unknown value of a known key leaves the default.
        assert_eq!(
            style_of(b"cell-border;pen;3;16;fg;0;1;style=wavy"),
            BorderStyle::Solid
        );
        assert_eq!(
            style_of(b"cell-border;pen;3;16;fg;0;1;style=solid"),
            BorderStyle::Solid
        );

        assert_eq!(
            pen_joints(b"cell-border;pen-round;15"),
            (BorderJoints::from_bits_truncate(15), true, None, None)
        );
        let (mask, round, outside, radius) = pen_joints(b"cell-border;pen-square;240");
        assert_eq!(mask.bits(), 240);
        assert!(!round);
        assert_eq!((outside, radius), (None, None));
        let (change, rows, cols) = expect_paint(b"cell-border;round;255;2;3");
        assert_eq!(
            as_joints(&change),
            (BorderJoints::from_bits_truncate(255), true, None, None)
        );
        assert_eq!((rows, cols), (2, 3));
        let (change, _, _) = expect_paint(b"cell-border;square;1;1;1");
        assert!(!as_joints(&change).1);
        assert_eq!(
            pen_joints(b"cell-border;pen-round;255;style=dotted"),
            (BorderJoints::from_bits_truncate(255), true, None, None)
        );
    }

    #[test]
    fn parse_outside_colour() {
        assert_eq!(
            pen_joints(b"cell-border;pen-round;15;outside=default").2,
            Some(BorderOutside::DefaultBg)
        );
        let (change, _, cols) = expect_paint(b"cell-border;round;255;2;3;outside=1a2b3c");
        assert_eq!(as_joints(&change).2, Some(BorderOutside::Rgb(0x1a2b3c)));
        assert_eq!(cols, 3);
        assert_eq!(
            pen_joints(b"cell-border;pen-round;1;outside=p7").2,
            Some(BorderOutside::Palette(7))
        );
        // Unknown keys and values are ignored; the last value wins.
        assert_eq!(
            pen_joints(b"cell-border;pen-round;1;outside=fg;shape=x").2,
            None
        );
        assert_eq!(pen_joints(b"cell-border;pen-round;1;outside=p256").2, None);
        // `0xff0000` fits the value charset `[a-z0-9-]`; it is an ignored colour, not malformed.
        assert_eq!(
            pen_joints(b"cell-border;pen-round;1;outside=0xff0000").2,
            None
        );
        assert_eq!(pen_joints(b"cell-border;pen-round;1;outside=fffee").2, None);
        assert_eq!(
            pen_joints(b"cell-border;pen-round;1;outside=1a2b3c;outside=p256").2,
            Some(BorderOutside::Rgb(0x1a2b3c))
        );
        let (change, _, _) = expect_paint(b"cell-border;square;1;1;1;outside=p1;outside=default");
        assert_eq!(as_joints(&change).2, Some(BorderOutside::DefaultBg));
        assert!(!as_joints(&change).1);
    }

    #[test]
    fn parse_radius() {
        assert_eq!(
            pen_joints(b"cell-border;pen-round;15;radius=64").3,
            Some(64)
        );
        let (change, _, _) = expect_paint(b"cell-border;round;1;2;3;outside=default;radius=256");
        assert_eq!(
            as_joints(&change),
            (
                BorderJoints::from_bits_truncate(1),
                true,
                Some(BorderOutside::DefaultBg),
                Some(256)
            )
        );
        // Absent, zero, out of range and malformed values leave it unchanged.
        assert_eq!(pen_joints(b"cell-border;pen-round;1").3, None);
        assert_eq!(pen_joints(b"cell-border;pen-round;1;radius=0").3, None);
        assert_eq!(pen_joints(b"cell-border;pen-round;1;radius=257").3, None);
        assert_eq!(pen_joints(b"cell-border;pen-round;1;radius=x").3, None);
        assert_eq!(
            pen_joints(b"cell-border;pen-round;1;radius=00064").3,
            Some(64)
        );
        assert_eq!(
            paint_joints(b"cell-border;round;1;1;1;radius=300;radius=32").3,
            Some(32)
        );
        assert_eq!(
            paint_joints(b"cell-border;round;1;1;1;radius=32;radius=0").3,
            Some(32)
        );
        assert_eq!(
            paint_joints(b"cell-border;round;1;1;1;radius=64;radius=300").3,
            Some(64)
        );
    }

    #[test]
    fn parse_pen_colours_and_ignored_extensions() {
        let (mask, stroke) = as_segments(&expect_pen(
            b"cell-border;pen;192;8;p4;1;0;style=double;future-key=x1",
        ));
        assert_eq!(mask.bits(), 192);
        assert_eq!(stroke.color, BorderColor::Palette(4));
        assert_eq!(stroke.width, 8);
        assert!(stroke.centered);
        assert!(!stroke.above);
        assert_eq!(stroke.style, BorderStyle::Double);

        let (change, rows, cols) = expect_paint(b"cell-border;set;3;8;fg;0;1;2;2");
        assert_eq!(as_segments(&change).1.color, BorderColor::DefaultFg);
        assert_eq!((rows, cols), (2, 2));

        let (mask, stroke) = as_segments(&expect_pen(b"cell-border;pen-clear;4095"));
        assert_eq!(mask.bits(), 4095);
        assert_eq!(stroke, BorderStroke::EMPTY);

        assert_eq!(
            parse_cell_border(b"cell-border;q"),
            Some(CellBorderCommand::Query)
        );

        // An unknown key with an unknown value is ignored, not rejected.
        let (_, stroke) = as_segments(&expect_pen(b"cell-border;pen;3;16;fg;0;1;a-b-c=1-2-3"));
        assert_eq!(stroke.priority, 0);
        assert_eq!(stroke.style, BorderStyle::Solid);
    }

    #[test]
    fn parse_colours() {
        let color_of = |payload: &[u8]| as_segments(&expect_pen(payload)).1.color;
        assert_eq!(
            color_of(b"cell-border;pen;3;16;0000ff;0;1"),
            BorderColor::Rgb(0x0000ff)
        );
        assert_eq!(
            color_of(b"cell-border;pen;3;16;FF00FF;0;1"),
            BorderColor::Rgb(0xff00ff)
        );
        assert_eq!(
            color_of(b"cell-border;pen;3;16;fF0eE1;0;1"),
            BorderColor::Rgb(0xff0ee1)
        );
        assert_eq!(
            color_of(b"cell-border;pen;3;16;p0004;0;1"),
            BorderColor::Palette(4)
        );
        assert_eq!(
            color_of(b"cell-border;pen;3;16;p255;0;1"),
            BorderColor::Palette(255)
        );
        assert_eq!(
            color_of(b"cell-border;pen;3;16;fg;0;1"),
            BorderColor::DefaultFg
        );

        for bad in [
            "cell-border;pen;3;16;p;0;1",
            "cell-border;pen;3;16;p1x;0;1",
            "cell-border;pen;3;16;p+1;0;1",
            "cell-border;pen;3;16;0x80c5b7;0;1",
            "cell-border;pen;3;16;80c5b;0;1",
            "cell-border;pen;3;16;80c5b7a;0;1",
            "cell-border;pen;3;16;80c5g7;0;1",
            "cell-border;pen;3;16;fgg;0;1",
            "cell-border;pen;3;16;FG;0;1",
            "cell-border;pen;3;16;;0;1",
            "cell-border;pen;3;16; fg;0;1",
        ] {
            assert_eq!(parse_cell_border(bad.as_bytes()), None, "accepted {bad:?}");
        }
    }

    #[test]
    fn parse_widths_up_to_a_quarter_cell() {
        assert_eq!(
            as_segments(&expect_pen(b"cell-border;pen;3;64;fg;0;1"))
                .1
                .width,
            64
        );
        assert_eq!(
            as_segments(&expect_pen(b"cell-border;pen;3;0064;fg;0;1"))
                .1
                .width,
            64
        );
        assert_eq!(parse_cell_border(b"cell-border;pen;3;65;fg;0;1"), None);
        assert_eq!(parse_cell_border(b"cell-border;pen;3;0;fg;0;1"), None);
        assert_eq!(parse_cell_border(b"cell-border;pen;3;00;fg;0;1"), None);
        assert_eq!(
            parse_cell_border(b"cell-border;pen;3;0000000000000065;fg;0;1"),
            None
        );
    }

    #[test]
    fn decimal_fields_are_digits_in_range() {
        let (change, rows, cols) = expect_paint(b"cell-border;clear;0004095;001;001");
        assert_eq!(as_segments(&change).0.bits(), 4095);
        assert_eq!((rows, cols), (1, 1));
        let (_, rows, cols) = expect_paint(b"cell-border;clear;1;65535;65535");
        assert_eq!((rows, cols), (65535, 65535));

        for bad in [
            "cell-border;clear;4096;1;1",
            "cell-border;clear;99999999999999999999;1;1",
            "cell-border;clear; 1;1;1",
            "cell-border;clear;-1;1;1",
            "cell-border;clear;1 ;1;1",
            "cell-border;clear;65536;1;1",
            "cell-border;clear;1;65536;1",
            "cell-border;clear;1;1;65536",
            "cell-border;clear;1;1;0",
            "cell-border;clear;0;1;1",
            "cell-border;clear;00;1;1",
            "cell-border;clear;1;1",
            "cell-border;clear;1;1;1;1",
            "cell-border;clear;1;1;1;",
            "cell-border;pen;0;16;fg;0;1",
            "cell-border;pen;4096;16;fg;0;1",
            "cell-border;pen;3;16;fg;2;1",
            "cell-border;pen;3;16;fg;0;2",
            "cell-border;pen;3;16;fg;-1;1",
            "cell-border;pen;3;16;fg;0;1;1",
            "cell-border;pen;3;16;fg;0",
            "cell-border;pen;3;16;fg",
            "cell-border;pen;3;16",
            "cell-border;pen;3",
            "cell-border;pen",
            "cell-border;pen-round;256",
            "cell-border;pen-square;0",
            "cell-border;pen-round;1;2",
            "cell-border;round;1;1;1;1",
            "cell-border;round;1;0;1",
            "cell-border;square;256;1;1",
            "cell-border;q;",
            "cell-border;q;style=solid",
            "cell-border;pen-clear;1;style=solid",
            "cell-border;clear;3;1;1;style=solid",
            "cell-border;set;1;16;fg;0;1;1;1;style=solid;1",
            "cell-border;unknown",
            "cell-border;",
            "cell-border",
            "cell-borderX;q",
            "cell_border;q",
            "CELL-BORDER;q",
            "cell-border;Q",
            "cell-border; pen;3;16;fg;0;1",
            "cell-border;pen ;3;16;fg;0;1",
            "cell-border;pen;3 ;16;fg;0;1",
            "",
            "q",
        ] {
            assert_eq!(parse_cell_border(bad.as_bytes()), None, "accepted {bad:?}");
        }
        assert_eq!(parse_cell_border(b"cell-border;pen;3;16;pen\xff;0;1"), None);
        assert_eq!(parse_cell_border(b"cell-border;pen;3;16;fg;0;\xff"), None);
    }

    #[test]
    fn extension_syntax_is_strict() {
        for bad in [
            "cell-border;pen;3;16;fg;0;1;style=sol=id",
            "cell-border;pen;3;16;fg;0;1;=solid",
            "cell-border;pen;3;16;fg;0;1;style=",
            "cell-border;pen;3;16;fg;0;1;style",
            "cell-border;pen;3;16;fg;0;1;Style=solid",
            "cell-border;pen;3;16;fg;0;1;style=DOUBLE",
            "cell-border;pen;3;16;fg;0;1;style=so_lid",
            "cell-border;pen;3;16;fg;0;1;style=solid;",
            "cell-border;pen;3;16;fg;0;1;priority=+1",
            "cell-border;pen;3;16;fg;0;1;priority= 1",
            "cell-border;pen;3;16;fg;0;1;priority=1 ",
            "cell-border;pen;3;16;fg;0;1;future key=x",
            "cell-border;pen;3;16;fg;0;1;future_key=x",
            "cell-border;pen;3;16;fg;0;1;future-key=x y",
            "cell-border;pen;3;16;fg;0;1;style=double;=x",
            "cell-border;pen;3;16;fg;0;1;;style=double",
            "cell-border;pen;3;16;fg;0;1;style=double;",
            "cell-border;set;1;16;fg;0;1;1;1;priority=16;x=y=z",
            "cell-border;pen-round;1;outside=#ff0000",
            "cell-border;pen-round;1;radius=64;outside=",
            "cell-border;round;1;1;1;radius=1;radius",
        ] {
            assert_eq!(parse_cell_border(bad.as_bytes()), None, "accepted {bad:?}");
        }
    }

    #[test]
    fn extension_keys_belong_to_their_operations() {
        // `outside` and `radius` are joint keys: ignored on a stroke command.
        let (_, stroke) = as_segments(&expect_pen(
            b"cell-border;pen;3;16;fg;0;1;outside=default;radius=64",
        ));
        assert_eq!(
            stroke,
            BorderStroke {
                width: 16,
                above: true,
                ..BorderStroke::EMPTY
            }
        );
        // `style` and `priority` are stroke keys: ignored on a joint operation.
        assert_eq!(
            pen_joints(b"cell-border;pen-round;1;style=double;priority=3"),
            (BorderJoints::CORNER_TOP_LEFT, true, None, None)
        );
    }

    #[test]
    fn repeated_keys_take_the_last_valid_value() {
        let priority_of = |payload: &[u8]| as_segments(&expect_pen(payload)).1.priority;
        assert_eq!(priority_of(b"cell-border;pen;3;16;fg;1;1;priority=3"), 3);
        assert_eq!(priority_of(b"cell-border;pen;3;16;fg;1;1;priority=99"), 0);
        assert_eq!(
            priority_of(b"cell-border;pen;3;16;fg;1;1;priority=3;priority=99"),
            3
        );
        assert_eq!(
            priority_of(b"cell-border;pen;3;16;fg;1;1;priority=99;priority=3"),
            3
        );
        assert_eq!(
            priority_of(b"cell-border;pen;3;16;fg;1;1;priority=15;priority=0000"),
            0
        );
        let style_of = |payload: &[u8]| as_segments(&expect_pen(payload)).1.style;
        assert_eq!(
            style_of(b"cell-border;pen;3;16;fg;1;1;style=double;style=dotted"),
            BorderStyle::Dotted
        );
        assert_eq!(
            style_of(b"cell-border;pen;3;16;fg;1;1;style=dotted;style=wavy"),
            BorderStyle::Dotted
        );
        // Positional fields are not extensions.
        assert_eq!(
            priority_of(b"cell-border;pen;3;16;fg;1;1;style=dashed;priority=2;style=dotted"),
            2
        );
    }

    #[test]
    fn payload_length_cap() {
        assert!(parse_cell_border(&padded_pen(256)).is_some());
        assert_eq!(parse_cell_border(&padded_pen(257)), None);
        assert_eq!(parse_cell_border(&padded_pen(1024)), None);
        assert!(parse_cell_border(b"cell-border;q").is_some());
        assert_eq!(parse_cell_border(b"cell-border;q;\0\0\0"), None);
    }

    #[test]
    fn parse_is_deterministic() {
        for payload in [
            &b"cell-border;set;3;16;80c5b7;0;1;1;20"[..],
            b"cell-border;round;255;5;20;radius=64",
            b"cell-border;pen;3;16;fg;1;1;priority=3;style=dashed",
            b"cell-border;pen-clear;4095",
        ] {
            assert_eq!(parse_cell_border(payload), parse_cell_border(payload));
        }
    }
}
