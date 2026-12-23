//! Where a sequence or character lands: VPA under origin mode, protection of
//! wide pairs, and joins that stay within a row.

use crate::terminal::Terminal;

fn run(bytes: &str) -> Terminal {
    let mut term = Terminal::new(10, 4);
    term.process(bytes.as_bytes());
    term
}

#[test]
fn vpa_is_relative_to_the_scroll_region_under_origin_mode() {
    for (bytes, row) in [
        ("\x1b[2;4r\x1b[?6h\x1b[1dX", 1),
        ("\x1b[1;2r\x1b[?6h\x1b[4dX", 1),
        ("\x1b[2;4r\x1b[4dX", 3),
    ] {
        let term = run(bytes);
        assert_eq!(
            term.active_grid().get(0, row).unwrap().c(),
            'X',
            "{bytes:?}"
        );
    }
}
