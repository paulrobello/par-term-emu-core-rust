// Rectangle operations (DECFRA, DECCRA, etc.)
use crate::terminal::*;

#[test]
fn test_decfra_fill_rectangle() {
    let mut term = Terminal::new(80, 24);
    term.process(b"\x1b[88;3;3;5;5$x");

    for row in 2..=4 {
        for col in 2..=4 {
            assert_eq!(term.grid().get(col, row).unwrap().c, 'X');
        }
    }
}

#[test]
fn deccara_and_decrara_underline_as_sgr_does() {
    let flags = |input: &str| {
        let mut term = crate::terminal::Terminal::new(8, 2);
        term.process(input.as_bytes());
        term.active_grid().get(0, 0).unwrap().flags
    };
    let plain = flags("A");
    let underlined = flags("\x1b[4mA");
    assert_eq!(flags("A\x1b[1;1;1;1;4$r"), underlined, "DECCARA 4");
    assert_eq!(flags("\x1b[4:3mA\x1b[1;1;1;1;0$r"), plain, "DECCARA 0");
    assert_eq!(flags("A\x1b[1;1;1;1;4$t"), underlined, "DECRARA 4");
    assert_eq!(flags("A\x1b[1;1;1;1;4$t\x1b[1;1;1;1;4$t"), plain);
    assert_eq!(flags("\x1b[4:3mA\x1b[1;1;1;1;4$t"), plain);
    assert_eq!(
        flags("\x1b[4:3mA\x1b[1;1;1;1;0$t\x1b[1;1;1;1;0$t").underline_style,
        underlined.underline_style
    );
}
