//! Relative Kitty placements, `P=`/`Q=`/`H=`/`V=` (R3-054).

use crate::terminal::Terminal;

/// 20x8 with a parent image (i=1, p=1) at the home cell, a stored image 2,
/// and the cursor at column 9, row 5.
fn with_parent() -> Terminal {
    let mut term = Terminal::with_scrollback(20, 8, 50);
    term.process(b"\x1b_Ga=T,f=32,s=1,v=1,i=1,p=1,q=2,C=1;/wAA/w==\x1b\\");
    term.process(b"\x1b_Ga=t,f=32,s=1,v=1,i=2,q=2;/wAA/w==\x1b\\");
    term.process(b"\x1b[6;10H");
    term
}

fn command(term: &mut Terminal, control: &str) -> String {
    term.process(format!("\x1b_G{control}\x1b\\").as_bytes());
    String::from_utf8(term.drain_responses()).unwrap()
}

/// `(image, placement, col, row)` of each placement.
fn placed(term: &Terminal) -> Vec<(u32, u32, usize, usize)> {
    term.all_graphics()
        .iter()
        .map(|g| {
            (
                g.kitty_image_id.unwrap(),
                g.kitty_placement_id.unwrap_or(0),
                g.position.0,
                g.position.1,
            )
        })
        .collect()
}

#[test]
fn a_child_is_placed_from_its_parent_and_leaves_the_cursor() {
    let mut term = with_parent();
    let reply = command(&mut term, "a=p,i=2,p=1,P=1,Q=1,H=2,V=1");
    assert_eq!(reply, "\x1b_Gi=2,p=1;OK\x1b\\");
    assert_eq!(placed(&term), [(1, 1, 0, 0), (2, 1, 2, 1)]);
    assert_eq!((term.cursor.col, term.cursor.row), (9, 5));
    // a=T takes the same path.
    command(
        &mut term,
        "a=T,f=32,s=1,v=1,i=3,p=1,P=2,Q=1,H=1,V=2;/wAA/w==",
    );
    assert_eq!(placed(&term)[2], (3, 1, 3, 3));
    assert_eq!((term.cursor.col, term.cursor.row), (9, 5));
}

#[test]
fn a_bad_parent_is_refused() {
    for (control, code) in [
        ("a=p,i=2,p=1,P=9,Q=1", "ENOPARENT"),
        ("a=p,i=2,p=1,P=1,Q=7", "ENOPARENT"),
        ("a=p,i=2,p=1,P=2,Q=1", "ECYCLE"),
    ] {
        let mut term = with_parent();
        let reply = command(&mut term, control);
        assert!(reply.contains(code), "{control}: {reply:?}");
        assert_eq!(placed(&term).len(), 1, "{control}");
    }

    // A parent re-placed under its own child.
    let mut term = with_parent();
    command(&mut term, "a=p,i=2,p=1,P=1,Q=1,q=2");
    let reply = command(&mut term, "a=p,i=1,p=1,P=2,Q=1");
    assert!(reply.contains("ECYCLE"), "{reply:?}");

    // Eight levels below the root are allowed, a ninth is not.
    let mut term = with_parent();
    for depth in 1..=9 {
        let parent = if depth == 1 { (1, 1) } else { (2, depth - 1) };
        let reply = command(
            &mut term,
            &format!("a=p,i=2,p={depth},P={},Q={}", parent.0, parent.1),
        );
        let expected = if depth <= 8 { ";OK" } else { "ETOODEEP" };
        assert!(reply.contains(expected), "{depth}: {reply:?}");
    }
}

#[test]
fn children_move_with_their_parent() {
    let mut term = with_parent();
    command(&mut term, "a=p,i=2,p=1,P=1,Q=1,H=2,V=1,q=2");
    // The parent placed again somewhere else.
    term.process(b"\x1b[3;5H");
    command(&mut term, "a=p,i=1,p=1,q=2,C=1");
    assert_eq!(placed(&term), [(1, 1, 4, 2), (2, 1, 6, 3)]);
    // A region that holds the parent and not the child.
    term.process(b"\x1b[1;3r\x1b[3;1H\n\x1b[r");
    assert_eq!(placed(&term), [(1, 1, 4, 1), (2, 1, 6, 2)]);
    // Scrolled into history, the parent still exists.
    term.process(b"\x1b[8;1H\n\n");
    assert_eq!(placed(&term), [(2, 1, 6, 0)]);
    assert_eq!(term.scrollback_graphics_count(), 1);
}

#[test]
fn children_are_deleted_with_their_parent() {
    for delete in [
        "a=d,d=i,i=1",
        "a=d,d=p,x=1,y=1",
        "a=t,f=32,s=1,v=1,i=1,q=2;/wAA/w==",
    ] {
        let mut term = with_parent();
        command(&mut term, "a=p,i=2,p=1,P=1,Q=1,H=2,V=1,q=2");
        command(&mut term, "a=p,i=2,p=2,P=2,Q=1,V=1,q=2");
        command(&mut term, delete);
        assert_eq!(placed(&term), [], "{delete}");
    }
    // Scrolled past the bottom margin.
    let mut term = with_parent();
    command(&mut term, "a=p,i=2,p=1,P=1,Q=1,H=2,V=1,q=2");
    term.process(b"\x1b[8T");
    assert_eq!(placed(&term), []);
}

#[test]
fn a_scroll_that_leaves_the_parent_keeps_the_child() {
    for seq in ["\x1b[2;1H\x1b[8L", "\x1b[2;5r\x1b[8T", "\x1b[2;5r\x1b[8S"] {
        let mut term = with_parent();
        command(&mut term, "a=p,i=2,p=1,P=1,Q=1,H=2,V=3,q=2");
        term.process(seq.as_bytes());
        assert_eq!(placed(&term), [(1, 1, 0, 0), (2, 1, 2, 3)], "{seq:?}");
    }
}

#[test]
fn scrolling_that_moves_nothing_does_no_parent_work() {
    let mut term = with_parent();
    command(&mut term, "a=p,i=2,p=1,P=1,Q=1,H=2,V=1,q=2");
    term.process(b"\x1b[?1049h\x1b[8;1H");
    let settled = term.graphics_store().relative_passes();
    term.process(&b"\n".repeat(200));
    term.process(b"\x1b[?1049l\x1b[5;8r\x1b[8;1H");
    term.process(&b"\n".repeat(200));
    assert_eq!(term.graphics_store().relative_passes(), settled);
    assert_eq!(placed(&term), [(1, 1, 0, 0), (2, 1, 2, 1)]);
}

/// The protocol: a virtual placement cannot also be a relative one.
#[test]
fn a_virtual_placement_cannot_be_relative() {
    let mut term = crate::terminal::Terminal::new(20, 6);
    term.process(b"\x1b_Ga=T,f=32,s=1,v=1,i=1,q=2;/wAA/w==\x1b\\");
    for command in [
        "a=p,i=1,p=2,U=1,P=1",
        "a=T,f=32,s=1,v=1,i=2,U=1,P=1;/wAA/w==",
    ] {
        term.drain_responses();
        term.process(format!("\x1b_G{command}\x1b\\").as_bytes());
        let reply = String::from_utf8(term.drain_responses()).unwrap();
        assert!(reply.contains("EINVAL"), "{command}: {reply:?}");
        assert_eq!(term.graphics_store().all_virtual_placements().len(), 0);
    }
}

/// A child placed while its parent is in history, or left behind by it, goes
/// beside the parent as soon as that is placed again.
#[test]
fn a_parent_placed_again_takes_its_children_back() {
    let mut term = with_parent();
    command(&mut term, "a=p,i=2,p=1,P=1,Q=1,H=2,V=2,q=2");
    command(&mut term, "a=p,i=2,p=2,P=2,Q=1,H=1,V=1,q=2");
    term.process(b"\x1b[1S");
    assert_eq!(placed(&term), [(2, 1, 2, 1), (2, 2, 3, 2)]);

    term.process(b"\x1b[3;1H");
    command(&mut term, "a=p,i=1,p=1,q=2,C=1");
    assert_eq!(placed(&term), [(2, 1, 2, 4), (2, 2, 3, 5), (1, 1, 0, 2)]);
}

#[test]
fn adding_children_settles_nothing() {
    let mut term = with_parent();
    let before = term.graphics_store().relative_passes();
    for placement in 1..=900 {
        command(&mut term, &format!("a=p,i=2,p={placement},P=1,Q=1,H=1,q=2"));
    }
    assert_eq!(term.graphics_count(), 901);
    assert_eq!(term.graphics_store().relative_passes(), before);
}
