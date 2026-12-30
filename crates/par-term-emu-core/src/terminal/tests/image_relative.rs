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

#[test]
fn scrolling_indexes_the_families_once() {
    let mut term = with_parent();
    term.process(b"\x1b[H");
    command(&mut term, "a=p,i=1,p=1,q=2,C=1,r=4000,c=1");
    command(&mut term, "a=p,i=2,p=1,P=1,Q=1,H=1,V=1,r=4000,c=1,q=2");
    term.process(b"\x1b[8;1H");
    let builds = term.graphics_store().link_builds();
    let settled = term.graphics_store().relative_passes();
    term.process(&b"\n".repeat(1000));
    // SD and SU in pairs, with the parent cut above the screen.
    term.process(&b"\x1b[1T\x1b[1S".repeat(500));
    assert!(term.graphics_store().link_builds() <= builds + 1);
    assert!(term.graphics_store().relative_passes() <= settled + 1);
    let spots: Vec<_> = term
        .all_graphics()
        .iter()
        .map(|g| (g.position, g.scroll_offset_rows))
        .collect();
    assert_eq!(spots, [((0, 0), 1000), ((1, 0), 999)]);
}

/// A scroll moves each family by one row count. A full settle after it must
/// find nothing left to do.
#[test]
fn a_scroll_leaves_every_child_beside_its_parent() {
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = move |n: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % n) as i64
    };
    for round in 0..300 {
        let mut term = with_parent();
        for step in 0..60 {
            let seq = match next(10) {
                0 => {
                    let (row, rows) = (next(8) + 1, next(5) + 1);
                    format!(
                        "\x1b[{row};3H\x1b_Ga=p,i=1,p={},r={rows},c=1,C=1,q=2\x1b\\",
                        next(2) + 1
                    )
                }
                1 | 2 => {
                    let (own, parent) = (next(6) + 1, next(2) + 1);
                    let (names, id) = match next(3) {
                        0 => (1, parent),
                        1 => (2, next(6) + 1),
                        _ => (1, 0),
                    };
                    format!(
                        "\x1b_Ga=p,i=2,p={own},P={names},Q={id},H={},V={},r={},c=1,q=2\x1b\\",
                        next(3),
                        next(9) - 4,
                        next(4) + 1
                    )
                }
                3 => {
                    let top = next(6) + 1;
                    format!("\x1b[{top};{}r", top + next(8 - top as u64) + 1)
                }
                4 => "\x1b[r".to_string(),
                5 => (["\x1b[?1049h", "\x1b[?1049l"][next(2) as usize]).to_string(),
                6 | 7 => format!("\x1b[{}S", next(3) + 1),
                _ => format!("\x1b[{}T", next(3) + 1),
            };
            term.process(seq.as_bytes());
            term.drain_responses();
            let spots = |term: &Terminal| -> Vec<_> {
                term.graphics_store()
                    .placements_of_both_screens()
                    .iter()
                    .map(|g| (g.id, g.position, g.scroll_offset_rows))
                    .collect()
            };
            let scrolled = spots(&term);
            term.graphics_store_mut().full_settle();
            assert_eq!(spots(&term), scrolled, "round {round} step {step} {seq:?}");
        }
    }
}

#[test]
fn a_child_named_by_image_alone_leaves_with_the_parent_it_got() {
    // The parent with a placement id, then without one.
    for (parent, delete) in [(",p=1", "a=d,d=i,i=1,p=1"), ("", "a=d,d=p,x=5,y=5")] {
        let mut term = Terminal::with_scrollback(80, 24, 50);
        for i in 1..=3 {
            command(&mut term, &format!("a=t,f=32,s=1,v=1,i={i},q=2;/wAA/w=="));
        }
        term.process(b"\x1b[5;5H");
        command(&mut term, &format!("a=p,i=1{parent},C=1,q=2"));
        term.process(b"\x1b[6;6H");
        command(&mut term, "a=p,i=2,p=9,C=1,q=2");
        // A child of placement 9, which then hangs from image 1 by itself.
        command(&mut term, "a=p,i=1,p=2,P=2,Q=9,H=1,q=2");
        command(&mut term, "a=p,i=2,p=9,P=1,H=1,q=2");
        assert_eq!(placed(&term).len(), 3, "{delete}");
        command(&mut term, delete);
        assert_eq!(placed(&term), [], "{delete}");
        term.process(b"\x1b[1;1H");
        command(&mut term, "a=p,i=3,p=7,C=1,q=2");
        command(&mut term, "a=d,d=i,i=3,p=7");
        assert_eq!(placed(&term), [], "{delete}");
    }
}

/// `count` placements of image 1 in cells of their own, then each `p=j` made
/// the child of `p=j+1` in the order of `links`. Returns the replies.
fn chain(term: &mut Terminal, count: u32, links: impl Iterator<Item = u32>) -> String {
    command(term, "a=t,f=32,s=1,v=1,i=1,q=2;/wAA/w==");
    term.process(b"\x1b[2;2H");
    for p in 1..=count {
        command(term, &format!("a=p,i=1,p={p},C=1,q=2"));
    }
    links
        .map(|j| command(term, &format!("a=p,i=1,p={j},P=1,Q={},H=1", j + 1)))
        .collect()
}

#[test]
fn a_chain_keeps_the_depth_limit_in_either_order() {
    for child_first in [true, false] {
        let mut term = Terminal::with_scrollback(80, 24, 50);
        let replies = if child_first {
            chain(&mut term, 9, 1..9)
        } else {
            chain(&mut term, 9, (1..9).rev())
        };
        assert!(!replies.contains(";E"), "{child_first}: {replies:?}");
        term.process(b"\x1b[10;20H");
        command(&mut term, "a=p,i=1,p=9,C=1,q=2");
        let mut cols: Vec<_> = placed(&term).iter().map(|p| (p.1, p.2, p.3)).collect();
        cols.sort_unstable();
        let expected: Vec<_> = (1..=9).map(|p| (p, 28 - p as usize, 9)).collect();
        assert_eq!(cols, expected, "{child_first}");
    }

    let mut term = Terminal::with_scrollback(80, 24, 50);
    let replies = chain(&mut term, 30, 1..30);
    assert!(replies.contains("ETOODEEP"), "{replies:?}");
    let store = term.graphics_store();
    let parent = |p: u32| {
        store
            .all_graphics()
            .iter()
            .find(|g| g.kitty_placement_id == Some(p))
            .and_then(|g| g.parent_placement_id)
    };
    for start in 1..=30 {
        let depth = std::iter::successors(parent(start), |&p| parent(p)).count();
        assert!(depth <= 8, "{start} has {depth} ancestors");
    }
}

#[test]
fn placing_again_beside_a_chain_settles_at_most_once() {
    let mut term = Terminal::with_scrollback(80, 24, 50);
    chain(&mut term, 9, (1..9).rev());
    command(&mut term, "a=p,i=1,p=20,C=1,q=2");
    // One placement nothing hangs from, and the root of the chain.
    for (again, at_most) in [(20, 0), (9, 1)] {
        term.process(b"\x1b[12;30H");
        let before = term.graphics_store().relative_passes();
        command(&mut term, &format!("a=p,i=1,p={again},C=1,q=2"));
        let passes = term.graphics_store().relative_passes() - before;
        assert!(passes <= at_most, "p={again}: {passes} passes");
    }
    let mut cols: Vec<_> = placed(&term)
        .iter()
        .filter(|p| p.1 <= 9)
        .map(|p| (p.1, p.2, p.3))
        .collect();
    cols.sort_unstable();
    let expected: Vec<_> = (1..=9).map(|p| (p, 38 - p as usize, 11)).collect();
    assert_eq!(cols, expected);
}

/// At the placement limit every new image evicts one. Only an eviction that
/// takes a parent, or a retransmission of one, has children to look for.
#[test]
fn evicting_a_childless_placement_settles_nothing() {
    let mut term = with_parent();
    term.graphics_store_mut().set_max_graphics(20);
    command(&mut term, "a=p,i=1,p=2,q=2,C=1");
    for p in 3..=20 {
        command(&mut term, &format!("a=p,i=1,p={p},q=2,C=1"));
    }
    // p=20 hangs from p=19: neither is the next to leave.
    command(&mut term, "a=p,i=1,p=20,P=1,Q=19,H=1,q=2");
    let settled = term.graphics_store().relative_passes();
    term.process(&b"\x1b[H\x1bPq#0;2;100;0;0#0~\x1b\\".repeat(10));
    for _ in 0..10 {
        command(&mut term, "a=t,f=32,s=1,v=1,i=2,q=2;/wAA/w==");
    }
    assert_eq!(term.graphics_count(), 20);
    assert_eq!(term.graphics_store().relative_passes(), settled);
}

#[test]
fn evicting_a_parent_as_the_oldest_left_takes_its_children() {
    let mut term = with_parent();
    term.graphics_store_mut().set_max_graphics(2);
    command(&mut term, "a=p,i=2,p=1,P=1,Q=1,H=1,q=2");
    command(&mut term, "a=p,i=2,p=2,P=2,Q=1,H=1,q=2");
    // Both are named, one by the incoming child, so the oldest left with its
    // whole family, the incoming one included.
    assert_eq!(placed(&term), []);
}

/// A relative parent above the first row has no saved line while the history
/// is shorter than the rows above it. It still holds its child.
#[test]
fn a_relative_parent_above_the_history_keeps_its_child() {
    let mut term = Terminal::with_scrollback(12, 8, 50);
    term.process(b"\x1b_Ga=T,i=1,p=1,f=32,s=1,v=1,C=1,q=2;/wAA/w==\x1b\\");
    for (image, parent, v) in [(2, 1, -1), (3, 2, 4)] {
        term.process(
            format!(
                "\x1b_Ga=T,i={image},p=1,f=32,s=1,v=1,P={parent},Q=1,H=2,V={v},q=2;/wAA/w==\x1b\\"
            )
            .as_bytes(),
        );
    }
    term.process(b"\x1b[8;1H");
    for row in [2, 1, 0] {
        term.process(b"\n");
        assert_eq!(placed(&term), [(3, 1, 4, row)]);
    }
    term.process(b"\x1b[3J");
    assert_eq!(placed(&term), []);
}

/// A resize finds the same: a relative parent above a short history stays
/// for its child.
#[test]
fn a_resize_keeps_a_relative_parent_above_the_history_for_its_child() {
    let mut term = Terminal::with_scrollback(12, 8, 50);
    term.process(b"\x1b_Ga=T,i=1,p=1,f=32,s=1,v=1,C=1,q=2;/wAA/w==\x1b\\");
    for (image, parent, v) in [(2, 1, -1), (3, 2, 4)] {
        term.process(
            format!(
                "\x1b_Ga=T,i={image},p=1,f=32,s=1,v=1,P={parent},Q=1,H=2,V={v},q=2;/wAA/w==\x1b\\"
            )
            .as_bytes(),
        );
    }
    term.resize(10, 8);
    assert_eq!(term.grid().scrollback_len(), 0);
    assert_eq!(placed(&term), [(1, 1, 0, 0), (3, 1, 4, 3)]);
    assert_eq!(term.scrollback_graphics_count(), 1);
    term.process(b"\x1b[3J");
    assert_eq!(placed(&term), [(1, 1, 0, 0)]);
}

/// A parent that is not relative and whose line the resize trimmed off the
/// history takes its child along.
#[test]
fn a_resize_that_trims_a_parents_line_takes_its_child() {
    let mut term = Terminal::with_scrollback(12, 8, 1);
    term.process(b"\x1b_Ga=T,i=1,p=1,f=32,s=1,v=1,C=1,q=2;/wAA/w==\x1b\\");
    term.process(b"\x1b_Ga=T,i=2,p=1,f=32,s=1,v=1,P=1,Q=1,V=7,q=2;/wAA/w==\x1b\\");
    term.process(format!("\x1b[2;1H{}", "abcdefghijkl".repeat(6)).as_bytes());
    assert_eq!(term.graphics_count(), 2);
    term.resize(6, 8);
    assert_eq!(placed(&term), []);
    assert_eq!(term.scrollback_graphics_count(), 0);
}
