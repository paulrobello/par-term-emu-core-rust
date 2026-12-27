use super::kill::REFUSE_KILL_THREAD;
use super::*;
use crate::mux::pane::test_support::ContextRecordingFactory;

/// Session `work` with a split window and a second window, and session
/// `other`; every pane runs `sleep 60`.
fn tree() -> (MuxTree, SessionId, Vec<WindowId>, PaneId) {
    let mut tree = MuxTree::new(Box::new(ContextRecordingFactory::default()));
    let work = tree.new_session("work", 80, 24).unwrap();
    let first = tree.session(work).unwrap().windows[0];
    let pane = tree.window(first).unwrap().panes()[0];
    let split = tree
        .split_pane(pane, SplitDirection::Vertical, 0.5, None)
        .unwrap();
    let second = tree.new_window(work, "w2", 80, 24).unwrap();
    tree.new_session("other", 80, 24).unwrap();
    (tree, work, vec![first, second], split)
}

fn refusing<R>(body: impl FnOnce() -> R) -> R {
    REFUSE_KILL_THREAD.set(true);
    let result = body();
    REFUSE_KILL_THREAD.set(false);
    result
}

/// The invariants hold and a save of `tree` restores with `windows` windows.
fn assert_restores(tree: &MuxTree, windows: usize) {
    tree.assert_indexes_consistent();
    let state = tree.to_persist_state();
    let restored =
        MuxTree::from_persist_state(&state, Box::new(ContextRecordingFactory::default()))
            .expect("the saved tree restores");
    assert_eq!(restored.windows.len(), windows);
    assert_eq!(restored.pane_count(), tree.pane_count());
}

#[test]
fn kill_pane_without_a_thread_leaves_a_tree_that_restores() {
    let (mut tree, _, _, split) = tree();
    refusing(|| tree.kill_pane(split)).unwrap();
    assert!(tree.pane(split).is_none());
    assert_restores(&tree, 3);
}

#[test]
fn kill_window_without_a_thread_leaves_a_tree_that_restores() {
    let (mut tree, _, windows, _) = tree();
    refusing(|| tree.kill_window(windows[0])).unwrap();
    assert_restores(&tree, 2);
}

#[test]
fn kill_session_without_a_thread_leaves_a_tree_that_restores() {
    let (mut tree, work, _, _) = tree();
    refusing(|| tree.kill_session(work)).unwrap();
    assert_restores(&tree, 1);
}

#[test]
fn respawn_without_a_thread_leaves_a_tree_that_restores() {
    let (mut tree, _, _, split) = tree();
    let plan = tree.begin_respawn(split, true, None, None).unwrap();
    let factory = tree.factory();
    let pane = factory
        .create_pane(split, plan.cols, plan.rows, None, &plan.context())
        .unwrap();
    refusing(|| tree.complete_respawn(plan, pane)).unwrap();
    assert_restores(&tree, 3);
}

#[test]
fn a_window_naming_a_missing_pane_still_saves_a_tree_that_restores() {
    let (mut tree, _, windows, split) = tree();
    tree.panes.remove(&split);
    let alone = tree.window(windows[1]).unwrap().active;
    tree.panes.remove(&alone);
    let state = tree.to_persist_state();
    let restored =
        MuxTree::from_persist_state(&state, Box::new(ContextRecordingFactory::default()))
            .expect("one broken window does not cost the file");
    assert_eq!(restored.windows.len(), 2);
    assert_eq!(restored.pane_count(), 2);
}
