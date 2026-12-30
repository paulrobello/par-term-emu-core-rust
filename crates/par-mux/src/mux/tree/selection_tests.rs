//! The selection follows the selected window and session, not their position.

use super::*;
use crate::mux::pane::test_support::ContextRecordingFactory;

/// Workspace `main` with sessions `first`, `second`, `third`; `second` is
/// displayed, holds windows `a`, `b`, `c`, and `b` is its active one.
fn tree() -> (MuxTree, Vec<SessionId>, Vec<WindowId>) {
    let mut tree = MuxTree::new(Box::new(ContextRecordingFactory::default()));
    let first = tree.new_session("first", 80, 24).unwrap();
    let second = tree.new_session("second", 80, 24).unwrap();
    let third = tree.new_session("third", 80, 24).unwrap();
    let a = tree.session(second).unwrap().windows[0];
    let b = tree.new_window(second, "b", 80, 24).unwrap();
    let c = tree.new_window(second, "c", 80, 24).unwrap();
    tree.select_window(b).unwrap();
    tree.display_session(second).unwrap();
    (tree, vec![first, second, third], vec![a, b, c])
}

fn active_window(tree: &MuxTree, session: SessionId) -> WindowId {
    let session = tree.session(session).unwrap();
    session.windows[session.active]
}

fn restore(state: &crate::mux::persist::PersistState) -> MuxTree {
    MuxTree::from_persist_state(state, Box::new(ContextRecordingFactory::default()))
        .expect("the state restores")
}

#[test]
fn killing_an_earlier_window_keeps_the_active_window() {
    let (mut tree, sessions, windows) = tree();
    tree.kill_window(windows[0]).unwrap();
    assert_eq!(active_window(&tree, sessions[1]), windows[1]);
}

#[test]
fn killing_the_last_pane_of_an_earlier_window_keeps_the_active_window() {
    let (mut tree, sessions, windows) = tree();
    let pane = tree.window(windows[0]).unwrap().active;
    tree.kill_pane(pane).unwrap();
    assert_eq!(active_window(&tree, sessions[1]), windows[1]);
}

#[test]
fn killing_the_active_window_selects_its_successor() {
    let (mut tree, sessions, windows) = tree();
    tree.kill_window(windows[1]).unwrap();
    assert_eq!(active_window(&tree, sessions[1]), windows[2]);
}

#[test]
fn killing_an_earlier_session_keeps_the_displayed_session() {
    let (mut tree, sessions, _) = tree();
    tree.kill_session(sessions[0]).unwrap();
    assert_eq!(tree.active_session(), Some(sessions[1]));
}

#[test]
fn a_dead_entry_dropped_at_restore_keeps_the_active_window() {
    let (tree, sessions, windows) = tree();
    let pane = tree.window(windows[0]).unwrap().active;
    let mut state = tree.to_persist_state();
    for window in state.sessions.iter_mut().flat_map(|s| s.windows.iter_mut()) {
        for entry in window.panes.iter_mut().filter(|p| p.id == pane.0) {
            entry.dead = true;
        }
    }
    let restored = restore(&state);
    assert!(
        restored.window(windows[0]).is_none(),
        "the entry is dropped"
    );
    assert_eq!(active_window(&restored, sessions[1]), windows[1]);
}

#[test]
fn a_missing_earlier_session_keeps_the_displayed_session_at_restore() {
    let (tree, sessions, _) = tree();
    let mut state = tree.to_persist_state();
    state.sessions.retain(|s| s.id != sessions[0].0);
    assert_eq!(restore(&state).active_session(), Some(sessions[1]));
}
