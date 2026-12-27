//! The named colors behind the runtime border color controls: what the
//! color palette shows, and the stops the border-color chord cycles
//! through. A color is stored one way everywhere it leaves the client —
//! lower-case `#rrggbb`, the spelling `[client] border-active-color` /
//! `border-color` and `select-pane -b` take.

use ratatui::style::Color as RtColor;

/// One named color: the palette's label and its color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct NamedColor {
    pub name: &'static str,
    pub color: RtColor,
}

const fn rgb(r: u8, g: u8, b: u8) -> RtColor {
    RtColor::Rgb(r, g, b)
}

/// The palette, once round the hue wheel starting next to the built-in
/// cyan, so the chord's first step from the default look is a small one.
pub(super) const NAMED_COLORS: &[NamedColor] = &[
    NamedColor {
        name: "blue",
        color: rgb(0x89, 0xb4, 0xfa),
    },
    NamedColor {
        name: "indigo",
        color: rgb(0xb4, 0xbe, 0xfe),
    },
    NamedColor {
        name: "violet",
        color: rgb(0xcb, 0xa6, 0xf7),
    },
    NamedColor {
        name: "magenta",
        color: rgb(0xf5, 0xc2, 0xe7),
    },
    NamedColor {
        name: "rose",
        color: rgb(0xeb, 0xa0, 0xac),
    },
    NamedColor {
        name: "red",
        color: rgb(0xff, 0x5c, 0x57),
    },
    NamedColor {
        name: "orange",
        color: rgb(0xff, 0x9f, 0x43),
    },
    NamedColor {
        name: "amber",
        color: rgb(0xff, 0xc9, 0x4d),
    },
    NamedColor {
        name: "yellow",
        color: rgb(0xf9, 0xe2, 0xaf),
    },
    NamedColor {
        name: "green",
        color: rgb(0xa6, 0xe3, 0xa1),
    },
    NamedColor {
        name: "mint",
        color: rgb(0x94, 0xe2, 0xd5),
    },
    NamedColor {
        name: "cyan",
        color: rgb(0x89, 0xdc, 0xeb),
    },
    NamedColor {
        name: "peach",
        color: rgb(0xfa, 0xb3, 0x87),
    },
    NamedColor {
        name: "gray",
        color: rgb(0x93, 0x99, 0xb2),
    },
];

/// A `#rrggbb` spelling (any case, surrounding spaces allowed) as a
/// color; `None` for anything else.
pub(super) fn rgb_of(hex: &str) -> Option<RtColor> {
    crate::mux::config::parse_hex_color(hex.trim()).map(|(r, g, b)| RtColor::Rgb(r, g, b))
}

/// A color as the lower-case `#rrggbb` the config file and the daemon
/// store; `None` for a color that is not an RGB triple.
pub(super) fn hex_of(color: RtColor) -> Option<String> {
    match color {
        RtColor::Rgb(r, g, b) => Some(format!("#{r:02x}{g:02x}{b:02x}")),
        _ => None,
    }
}

pub(super) fn channels_of(color: RtColor) -> Option<(u8, u8, u8)> {
    match color {
        RtColor::Rgb(r, g, b) => Some((r, g, b)),
        _ => None,
    }
}

/// The palette index of the named color equal to `color`, if it is one
/// (the palette's own index is one more: `default` comes first).
pub(super) fn named_index(color: RtColor) -> Option<usize> {
    NAMED_COLORS.iter().position(|named| named.color == color)
}

/// `color` at 55 percent brightness: a stop's unfocused border, the same
/// hue one shade darker.
fn dimmed(color: RtColor) -> RtColor {
    match color {
        RtColor::Rgb(r, g, b) => {
            let scale = |v: u8| (u16::from(v) * 55 / 100) as u8;
            RtColor::Rgb(scale(r), scale(g), scale(b))
        }
        other => other,
    }
}

/// One stop of the border-color chord: the focused border's color and
/// the unfocused one, `None` being the built-in look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct BorderPreset {
    pub name: &'static str,
    pub active: Option<RtColor>,
    pub plain: Option<RtColor>,
}

/// The chord's stops: the built-in look, then every named color with its
/// dimmed shade beside it.
pub(super) const BORDER_PRESET_COUNT: usize = 1 + NAMED_COLORS.len();

/// Stop `index` of the chord (`0` is the built-in look); `None` past the
/// last stop.
pub(super) fn border_preset(index: usize) -> Option<BorderPreset> {
    match index.checked_sub(1) {
        None => Some(BorderPreset {
            name: "default",
            active: None,
            plain: None,
        }),
        Some(named) => NAMED_COLORS.get(named).map(|named| BorderPreset {
            name: named.name,
            active: Some(named.color),
            plain: Some(dimmed(named.color)),
        }),
    }
}

/// The stop whose two colors are exactly the ones in force.
pub(super) fn border_preset_index(
    active: Option<RtColor>,
    plain: Option<RtColor>,
) -> Option<usize> {
    (0..BORDER_PRESET_COUNT).find(|&index| {
        border_preset(index).is_some_and(|preset| preset.active == active && preset.plain == plain)
    })
}

/// The stop after the one the colors in force are, wrapping past the
/// last. Colors that are no stop (typed by hand) step to the first named
/// color.
pub(super) fn next_border_preset(active: Option<RtColor>, plain: Option<RtColor>) -> BorderPreset {
    let index = match border_preset_index(active, plain) {
        Some(index) => (index + 1) % BORDER_PRESET_COUNT,
        None => 1,
    };
    border_preset(index).expect("the index is below BORDER_PRESET_COUNT")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every stop round-trips: applying one and asking for "the stop
    /// after" lands on the next, and the last wraps to the built-in look.
    #[test]
    fn border_presets_follow_each_other_and_wrap() {
        assert_eq!(border_preset(BORDER_PRESET_COUNT), None);
        let mut active = None;
        let mut plain = None;
        for index in 1..BORDER_PRESET_COUNT {
            let next = next_border_preset(active, plain);
            assert_eq!(border_preset_index(next.active, next.plain), Some(index));
            assert_eq!(next.name, NAMED_COLORS[index - 1].name);
            assert_ne!(next.active, next.plain, "a stop's two colors differ");
            active = next.active;
            plain = next.plain;
        }
        let wrapped = next_border_preset(active, plain);
        assert_eq!(
            (wrapped.name, wrapped.active, wrapped.plain),
            ("default", None, None)
        );
        assert_eq!(border_preset_index(None, None), Some(0));
    }

    /// Colors typed by hand are no stop: the chord steps to the first
    /// named color instead of staying put.
    #[test]
    fn hand_typed_colors_step_to_the_first_named_color() {
        let active = RtColor::Rgb(1, 2, 3);
        let plain = RtColor::Rgb(4, 5, 6);
        assert_eq!(border_preset_index(Some(active), Some(plain)), None);
        let next = next_border_preset(Some(active), Some(plain));
        assert_eq!(next.name, "blue");
    }

    /// The two spellings of a color convert into each other, and the
    /// stored spelling is lower-case.
    #[test]
    fn hex_and_color_convert_into_each_other() {
        assert_eq!(rgb_of("#FF8800"), Some(RtColor::Rgb(0xff, 0x88, 0x00)));
        assert_eq!(rgb_of(" #ff8800 "), rgb_of("#ff8800"));
        assert_eq!(rgb_of("red"), None);
        assert_eq!(rgb_of("#ff00"), None);
        assert_eq!(
            hex_of(RtColor::Rgb(0xff, 0x88, 0x00)).as_deref(),
            Some("#ff8800")
        );
        assert_eq!(hex_of(RtColor::Reset), None);
        assert_eq!(named_index(RtColor::Rgb(0xff, 0x5c, 0x57)), Some(5));
        assert_eq!(NAMED_COLORS[5].name, "red");
        assert_eq!(named_index(RtColor::Reset), None);
    }

    /// The palette's names and colors are distinct, so a name names one
    /// color and the chord has a stop per name.
    #[test]
    fn named_colors_are_distinct() {
        for (i, a) in NAMED_COLORS.iter().enumerate() {
            for b in &NAMED_COLORS[i + 1..] {
                assert_ne!(a.name, b.name, "two colors share a name");
                assert_ne!(a.color, b.color, "two names share a color");
            }
        }
    }
}
