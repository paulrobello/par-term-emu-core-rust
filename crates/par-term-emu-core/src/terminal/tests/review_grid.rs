//! Kitty animation data, erases, rectangle copies, reflow and exports
//! (CORE-05, 07, 08, 09, 14, 22).

use crate::terminal::Terminal;

/// A one-pixel Kitty command for image 1.
fn kitty(control: &str, pixel: &str) -> Vec<u8> {
    format!("\x1b_G{control},q=2;{pixel}\x1b\\").into_bytes()
}

const RED: &str = "/wAA/w==";
const GREEN: &str = "AP8A/w==";

#[test]
fn deleting_an_image_frees_its_animation() {
    let mut term = Terminal::new(20, 4);
    term.process(&kitty("a=T,f=32,s=1,v=1,i=1", RED));
    term.process(&kitty("a=f,f=32,s=1,v=1,i=1", GREEN));
    assert!(term.graphics_store().get_animation(1).is_some());
    term.process(b"\x1b_Ga=d,d=I,i=1\x1b\\");
    assert!(term.graphics_store().get_animation(1).is_none());
    assert_eq!(term.graphics_store().retained_bytes(), 0);
}

#[test]
fn animation_frames_are_charged_to_the_shared_budget() {
    let mut term = Terminal::new(20, 4);
    let charged = |term: &Terminal| {
        (
            term.output_budget.budget.graphics_bytes(),
            term.graphics_store().retained_bytes(),
        )
    };
    term.process(&kitty("a=T,f=32,s=1,v=1,i=1", RED));
    term.process(&kitty("a=f,f=32,s=1,v=1,i=1", GREEN));
    let (budget, retained) = charged(&term);
    assert_eq!(budget, retained);
    term.graphics_store_mut().remove_animation(1);
    let (budget, retained) = charged(&term);
    assert_eq!(budget, retained);
}

#[test]
fn an_erase_below_or_above_ends_the_soft_wrap_of_what_it_erased() {
    for erase in ["\x1b[H\x1b[J", "\x1b[H\x1b[?J"] {
        let mut term = Terminal::new(10, 3);
        term.process(format!("0123456789ABC{erase}a\r\nb").as_bytes());
        assert!(term.content().starts_with("a\nb"), "{erase:?}");
    }
    // ED 1 from the end of the wrapped-into row erases both rows whole.
    for erase in ["\x1b[2;10H\x1b[1J", "\x1b[2;10H\x1b[?1J"] {
        let mut term = Terminal::new(10, 3);
        term.process(format!("0123456789ABC{erase}\x1b[Ha\r\nb").as_bytes());
        assert!(term.content().starts_with("a\nb"), "{erase:?}");
        assert!(!term.grid().is_line_wrapped(1), "{erase:?}");
    }
    // An ED 1 ending inside a wrapped row leaves it joined to the next.
    let mut term = Terminal::new(10, 3);
    term.process(b"0123456789ABC\x1b[1;5H\x1b[1J");
    assert!(term.grid().is_line_wrapped(0));
}
