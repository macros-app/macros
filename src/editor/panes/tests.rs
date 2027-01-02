use super::{Child, Dir, SplitAxis, WindowLayout, union_bounds};
use gpui::{AppContext, Bounds, point, px};
use std::collections::HashMap;

#[test]
fn window_layout_resize_nudges_nearest_matching_split() {
    // [0 | 1] horizontal split (ratio 0.5).
    let mut l = WindowLayout::Leaf(0).split(0, SplitAxis::Horizontal, 1, 0.5);
    // Enlarge pane 0 horizontally: it's in `a`, so ratio grows.
    assert!(l.resize(0, SplitAxis::Horizontal, 0.1));
    if let WindowLayout::Split { ratio, .. } = &l {
        assert!((*ratio - 0.6).abs() < 1e-6, "ratio grew toward pane 0");
    } else {
        panic!("expected split");
    }
    // Enlarging pane 1 (in `b`) shrinks the ratio.
    assert!(l.resize(1, SplitAxis::Horizontal, 0.1));
    if let WindowLayout::Split { ratio, .. } = &l {
        assert!((*ratio - 0.5).abs() < 1e-6);
    }
    // A vertical resize finds no vertical split here.
    assert!(!l.resize(0, SplitAxis::Vertical, 0.1));
}

#[test]
fn window_layout_split_leaves_and_remove() {
    // One pane.
    let l = WindowLayout::Leaf(0);
    let leaves = l.leaves();
    assert_eq!(leaves, vec![0]);

    // Split 0 below into [0, 1], then split 1 right into [0, [1, 2]].
    let l = l.split(0, SplitAxis::Vertical, 1, 0.5);
    let l = l.split(1, SplitAxis::Horizontal, 2, 0.5);
    let leaves = l.leaves();
    assert_eq!(
        leaves,
        vec![0, 1, 2],
        "in-order traversal is the cycle order"
    );

    // Remove pane 1 — its split collapses to sibling 2.
    let l = l.remove(1).expect("not the whole layout");
    let leaves = l.leaves();
    assert_eq!(leaves, vec![0, 2]);

    // Removing the last leaf yields None.
    let single = WindowLayout::Leaf(7);
    assert!(single.remove(7).is_none());
}

#[test]
fn layout_split_ratio_and_path_helpers() {
    // A narrow split: the existing pane keeps 0.22.
    let l = WindowLayout::Leaf(0).split(0, SplitAxis::Horizontal, 1, 0.22);
    if let WindowLayout::Split { ratio, .. } = &l {
        assert!((*ratio - 0.22).abs() < 1e-6);
    } else {
        panic!("expected split");
    }
    // Nest: [0, [1, 2]] (split 1 below). The inner split is at path [B].
    let mut l = l.split(1, SplitAxis::Vertical, 2, 0.5);
    // node_at: root is a split; [B] is the inner split; [A] is leaf 0.
    assert!(matches!(l.node_at(&[]), Some(WindowLayout::Split { .. })));
    assert!(matches!(
        l.node_at(&[Child::A]),
        Some(WindowLayout::Leaf(0))
    ));
    assert!(matches!(
        l.node_at(&[Child::B]),
        Some(WindowLayout::Split { .. })
    ));
    // set_ratio_at the inner split; clamps to [0.1, 0.9].
    assert!(l.set_ratio_at(&[Child::B], 2.0));
    if let Some(WindowLayout::Split { ratio, .. }) = l.node_at(&[Child::B]) {
        assert!((*ratio - 0.9).abs() < 1e-6, "clamped to 0.9");
    } else {
        panic!("expected inner split");
    }
    // A path into a leaf isn't a split.
    assert!(!l.set_ratio_at(&[Child::A], 0.5));
}

#[test]
fn window_directions_balance_and_moves() {
    use WindowLayout::*;
    // [1 | [2 / 3]]
    let mut l = Split {
        axis: SplitAxis::Horizontal,
        ratio: 0.3,
        default_ratio: None,
        a: Box::new(Leaf(1)),
        b: Box::new(Split {
            axis: SplitAxis::Vertical,
            ratio: 0.5,
            default_ratio: None,
            a: Box::new(Leaf(2)),
            b: Box::new(Leaf(3)),
        }),
    };
    assert_eq!(l.neighbor(1, Dir::Right), Some(2));
    assert_eq!(l.neighbor(2, Dir::Left), Some(1));
    assert_eq!(l.neighbor(3, Dir::Left), Some(1));
    assert_eq!(l.neighbor(2, Dir::Down), Some(3));
    assert_eq!(l.neighbor(3, Dir::Up), Some(2));
    assert_eq!(l.neighbor(1, Dir::Left), None);
    assert_eq!(l.neighbor(1, Dir::Up), None);
    l.balance();
    if let Split { ratio, .. } = &l {
        assert!((ratio - 0.5).abs() < 1e-6);
    }
    // Three side by side balance to thirds.
    let mut three = Split {
        axis: SplitAxis::Horizontal,
        ratio: 0.8,
        default_ratio: None,
        a: Box::new(Leaf(1)),
        b: Box::new(Split {
            axis: SplitAxis::Horizontal,
            ratio: 0.2,
            default_ratio: None,
            a: Box::new(Leaf(2)),
            b: Box::new(Leaf(3)),
        }),
    };
    three.balance();
    let rects = three.rects();
    for (_, (l, _, r, _)) in &rects {
        assert!(((r - l) - 1.0 / 3.0).abs() < 1e-5, "{rects:?}");
    }
    // Move 3 to the far left: it spans the full height there.
    let moved = l.move_far(3, Dir::Left);
    let rects = moved.rects();
    let r3 = rects.iter().find(|(id, _)| *id == 3).unwrap().1;
    assert_eq!((r3.0, r3.1, r3.3), (0.0, 0.0, 1.0));
    let leaves = moved.leaves();
    assert_eq!(leaves, vec![3, 1, 2]);
    // Relabel swaps places.
    let mut sw = moved;
    sw.relabel(&HashMap::from([(3, 1), (1, 3)]));
    let leaves = sw.leaves();
    assert_eq!(leaves, vec![1, 3, 2]);
}

#[test]
fn union_bounds_covers_all_rects() {
    let a = Bounds::from_corners(point(px(0.), px(0.)), point(px(10.), px(10.)));
    let b = Bounds::from_corners(point(px(20.), px(5.)), point(px(30.), px(40.)));
    let u = union_bounds(&[a, b]).unwrap();
    assert_eq!(u.left(), px(0.));
    assert_eq!(u.top(), px(0.));
    assert_eq!(u.right(), px(30.));
    assert_eq!(u.bottom(), px(40.));
    assert!(union_bounds(&[]).is_none());
}

#[test]
fn reset_ratio_at_restores_equal_and_custom_default_ratios() {
    // Standard 50/50 horizontal split dragged to 0.78 resets to 0.5.
    let mut h = WindowLayout::Leaf(0).split(0, SplitAxis::Horizontal, 1, 0.5);
    assert!(h.set_ratio_at(&[], 0.78));
    assert!(h.reset_ratio_at(&[]));
    assert!(matches!(h, WindowLayout::Split { ratio, .. } if (ratio - 0.5).abs() < 1e-6));

    // Standard 50/50 vertical split dragged to 0.25 resets to 0.5.
    let mut v = WindowLayout::Leaf(0).split(0, SplitAxis::Vertical, 1, 0.5);
    assert!(v.set_ratio_at(&[], 0.25));
    assert!(v.reset_ratio_at(&[]));
    assert!(matches!(v, WindowLayout::Split { ratio, .. } if (ratio - 0.5).abs() < 1e-6));

    // Three same-axis panes: outer reset balances 1:2 (1/3), inner reset balances 1:1 (0.5).
    let mut three = WindowLayout::Leaf(0)
        .split(0, SplitAxis::Horizontal, 1, 0.5)
        .split(1, SplitAxis::Horizontal, 2, 0.5);
    assert!(three.set_ratio_at(&[], 0.75));
    assert!(three.set_ratio_at(&[Child::B], 0.2));
    assert!(three.reset_ratio_at(&[]));
    assert!(three.reset_ratio_at(&[Child::B]));
    for (_, (l, _, r, _)) in three.rects() {
        assert!(((r - l) - 1.0 / 3.0).abs() < 1e-5);
    }

    // Custom-ratio split (e.g. sidebar at 0.22) resets back to 0.22.
    let mut sidebar = WindowLayout::Leaf(0).split(0, SplitAxis::Horizontal, 1, 0.22);
    assert!(sidebar.set_ratio_at(&[], 0.48));
    assert!(sidebar.reset_ratio_at(&[]));
    assert!(matches!(sidebar, WindowLayout::Split { ratio, .. } if (ratio - 0.22).abs() < 1e-6));

    // Leaf path is a no-op.
    assert!(!sidebar.reset_ratio_at(&[Child::A]));
}

#[gpui::test]
fn double_clicking_split_divider_resets_ratio_to_default(cx: &mut gpui::TestAppContext) {
    use crate::editor::Editor;
    use gpui::{
        Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Pixels, PlatformInput, Point,
    };

    crate::editor::test_context(cx);
    let (ed, vcx) = cx.add_window_view(|_w, cx| Editor::new(cx));

    let double_click = |vcx: &mut gpui::VisualTestContext, pos: Point<Pixels>| {
        vcx.update(|window, cx| {
            window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    position: pos,
                    modifiers: Modifiers::default(),
                    button: MouseButton::Left,
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            window.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    position: pos,
                    modifiers: Modifiers::default(),
                    button: MouseButton::Left,
                    click_count: 1,
                }),
                cx,
            );
            window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    position: pos,
                    modifiers: Modifiers::default(),
                    button: MouseButton::Left,
                    click_count: 2,
                    first_mouse: false,
                }),
                cx,
            );
            window.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    position: pos,
                    modifiers: Modifiers::default(),
                    button: MouseButton::Left,
                    click_count: 2,
                }),
                cx,
            );
        });
        vcx.run_until_parked();
    };

    // 1. Horizontal split (side-by-side buffers) resized to 0.75 -> double-click resets to 0.5.
    ed.update(vcx, |e, cx| {
        e.split_window(SplitAxis::Horizontal, cx);
        assert!(e.layout.set_ratio_at(&[], 0.75));
        cx.notify();
    });
    vcx.update(|window, _| window.refresh());
    let gap_mid = ed.read_with(vcx, |e, _| {
        let b0 = e.pane_bounds.iter().find(|(id, _)| *id == 0).unwrap().1;
        let b1 = e.pane_bounds.iter().find(|(id, _)| *id == 1).unwrap().1;
        point(
            px((f32::from(b0.right()) + f32::from(b1.left())) * 0.5),
            px((f32::from(b0.top()) + f32::from(b0.bottom())) * 0.5),
        )
    });
    double_click(vcx, gap_mid);
    ed.read_with(vcx, |e, _| {
        assert!(e.resizing.is_none());
        assert!(
            matches!(e.layout, WindowLayout::Split { ratio, .. } if (ratio - 0.5).abs() < 1e-6),
            "expected horizontal split reset to 0.5"
        );
    });

    // 2. Vertical split (stacked buffers) resized to 0.3 -> double-click resets to 0.5.
    ed.update(vcx, |e, cx| {
        e.delete_other_windows(cx);
        e.split_window(SplitAxis::Vertical, cx);
        assert!(e.layout.set_ratio_at(&[], 0.3));
        cx.notify();
    });
    vcx.update(|window, _| window.refresh());
    let gap_mid = ed.read_with(vcx, |e, _| {
        let leaves = e.layout.leaves();
        let cards = e.pane_card_bounds.borrow();
        let mut sorted: Vec<_> = leaves
            .iter()
            .filter_map(|id| cards.get(id).copied().map(|b| (*id, b)))
            .collect();
        sorted.sort_by(|a, b| a.1.top().partial_cmp(&b.1.top()).unwrap());
        let top = sorted[0].1;
        let bottom = sorted[1].1;
        point(
            px((f32::from(top.left()) + f32::from(top.right())) * 0.5),
            px((f32::from(top.bottom()) + f32::from(bottom.top())) * 0.5),
        )
    });
    double_click(vcx, gap_mid);
    ed.read_with(vcx, |e, _| {
        assert!(e.resizing.is_none());
        assert!(
            matches!(e.layout, WindowLayout::Split { ratio, .. } if (ratio - 0.5).abs() < 1e-6),
            "expected vertical split reset to 0.5"
        );
    });

    // 3. Custom-ratio split (sidebar 0.22) resized to 0.5 -> double-click resets to 0.22.
    ed.update(vcx, |e, cx| {
        e.delete_other_windows(cx);
        e.split_window_ratio(SplitAxis::Horizontal, 0.22, cx);
        assert!(e.layout.set_ratio_at(&[], 0.5));
        cx.notify();
    });
    vcx.update(|window, _| window.refresh());
    let gap_mid = ed.read_with(vcx, |e, _| {
        let leaves = e.layout.leaves();
        let mut sorted: Vec<_> = e
            .pane_bounds
            .iter()
            .copied()
            .filter(|(id, _)| leaves.contains(id))
            .collect();
        sorted.sort_by(|a, b| a.1.left().partial_cmp(&b.1.left()).unwrap());
        let left = sorted[0].1;
        let right = sorted[1].1;
        point(
            px((f32::from(left.right()) + f32::from(right.left())) * 0.5),
            px((f32::from(left.top()) + f32::from(left.bottom())) * 0.5),
        )
    });
    double_click(vcx, gap_mid);
    ed.read_with(vcx, |e, _| {
        assert!(e.resizing.is_none());
        assert!(
            matches!(e.layout, WindowLayout::Split { ratio, .. } if (ratio - 0.22).abs() < 1e-6),
            "expected sidebar split reset to 0.22"
        );
    });
}

#[gpui::test]
fn pane_header_close_restores_previous_pane_buffer_before_closing_split(
    cx: &mut gpui::TestAppContext,
) {
    use crate::editor::{Editor, make_document};

    crate::editor::test_context(cx);
    let ed = cx.new(Editor::new);
    ed.update(cx, |e, cx| {
        e.switch_to_doc(make_document("main.rs".into(), None, "fn main() {}\n"));
        e.split_window(SplitAxis::Horizontal, cx);
        let right = e.layout.leaves()[1];
        e.select_pane(right, cx);
        e.switch_to_doc(make_document("zsh".into(), None, ""));
        // Opening another buffer in the right pane records `zsh` in that pane's history.
        e.switch_to_doc(make_document("notes.md".into(), None, "hi\n"));
        // Focusing the left pane and returning must not disturb pane history.
        let left = e.layout.leaves()[0];
        e.select_pane(left, cx);
        e.select_pane(right, cx);

        // Closing `notes.md` returns the right pane to `zsh` and keeps the split open.
        e.pane_header_close(right, cx);
        assert_eq!(e.layout.leaves().len(), 2, "split stays open");
        assert_eq!(e.pane(right).unwrap().buffer, "zsh");
        assert_eq!(e.active.name, "zsh");
        assert!(e.doc("notes.md").is_none(), "closed buffer was killed");

        // Now no other unshown recent buffer remains in the right pane (`main.rs` is in
        // the left pane), so closing `zsh` kills it and collapses the split.
        e.pane_header_close(right, cx);
        assert_eq!(e.layout.leaves().len(), 1, "split collapsed");
        assert_eq!(e.active.name, "main.rs");
        assert!(e.doc("zsh").is_none(), "terminal buffer was killed");
    });
}

#[gpui::test]
fn pane_header_close_kills_buffer_even_when_shown_in_other_pane(cx: &mut gpui::TestAppContext) {
    use crate::editor::{Editor, make_document};

    crate::editor::test_context(cx);
    let ed = cx.new(Editor::new);
    ed.update(cx, |e, cx| {
        e.switch_to_doc(make_document("main.rs".into(), None, "code\n"));
        e.split_window(SplitAxis::Horizontal, cx);
        let right = e.layout.leaves()[1];

        // Closing a cloned pane via the header "x" kills `main.rs` rather than
        // just hiding it, and collapses the split cleanly.
        e.pane_header_close(right, cx);
        assert_eq!(e.layout.leaves().len(), 1);
        assert!(
            e.doc("main.rs").is_none(),
            "buffer must be closed, not hidden"
        );

        // Split with `other.rs` and `zsh`, then switch the right pane to `other.rs`
        // (so both panes display it). Hitting "x" closes `other.rs` completely and
        // returns the right pane to `zsh`.
        e.switch_to_doc(make_document("other.rs".into(), None, "other\n"));
        e.split_window(SplitAxis::Horizontal, cx);
        let right = e.layout.leaves()[1];
        e.select_pane(right, cx);
        e.switch_to_doc(make_document("zsh".into(), None, ""));
        e.switch_to_buffer("other.rs", cx);

        e.pane_header_close(right, cx);
        assert_eq!(
            e.layout.leaves().len(),
            2,
            "split stays open with previous buffer"
        );
        assert_eq!(e.pane(right).unwrap().buffer, "zsh");
        assert!(
            e.doc("other.rs").is_none(),
            "buffer must be closed, not hidden"
        );
    });
}

#[gpui::test]
fn pane_history_tracks_renames_and_kill_buffer_prefers_pane_history(cx: &mut gpui::TestAppContext) {
    use crate::editor::{Editor, make_document};

    crate::editor::test_context(cx);
    let ed = cx.new(Editor::new);
    ed.update(cx, |e, cx| {
        e.switch_to_doc(make_document("main.rs".into(), None, "code\n"));
        e.split_window(SplitAxis::Horizontal, cx);
        let left = e.layout.leaves()[0];
        let right = e.layout.leaves()[1];
        e.select_pane(right, cx);
        e.switch_to_doc(make_document("zsh".into(), None, ""));
        e.switch_to_doc(make_document("notes.md".into(), None, "hi\n"));

        // Simulate a terminal auto-rename while `zsh` sits in the pane's history.
        e.rename_buffer_named("zsh", "zsh · cargo test", cx)
            .unwrap();

        // Visit the left pane and return so `main.rs` is at the top of global `inactive`.
        e.select_pane(left, cx);
        e.select_pane(right, cx);

        // `kill-buffer` (`C-x k`) should restore the renamed terminal from this pane's
        // history rather than duplicating `main.rs` from global `inactive`.
        e.kill_active_buffer(cx);
        assert_eq!(e.layout.leaves().len(), 2);
        assert_eq!(e.active.name, "zsh · cargo test");
        assert_eq!(e.pane(right).unwrap().buffer, "zsh · cargo test");
    });
}

#[gpui::test]
fn pane_header_close_prompts_for_modified_file_buffers(cx: &mut gpui::TestAppContext) {
    use crate::editor::{Editor, MinibufferPurpose, PendingAction, make_document};
    use std::path::PathBuf;

    crate::editor::test_context(cx);
    let ed = cx.new(Editor::new);
    ed.update(cx, |e, cx| {
        e.switch_to_doc(make_document("main.rs".into(), None, "code\n"));
        e.split_window(SplitAxis::Horizontal, cx);
        let right = e.layout.leaves()[1];
        e.select_pane(right, cx);
        e.switch_to_doc(make_document("zsh".into(), None, ""));
        e.switch_to_doc(make_document(
            "dirty.rs".into(),
            Some(PathBuf::from("/tmp/dirty.rs")),
            "unsaved\n",
        ));
        e.active.modified = true;

        // With `zsh` behind `dirty.rs`, close prompts KillBuffer (keeping the split).
        e.pane_header_close(right, cx);
        assert!(matches!(
            e.minibuffer.as_ref().map(|m| &m.purpose),
            Some(MinibufferPurpose::Confirm(PendingAction::KillBuffer(n))) if n == "dirty.rs"
        ));
        e.mb_abort(cx);
        assert_eq!(e.active.name, "dirty.rs");
        e.perform(PendingAction::KillBuffer("dirty.rs".into()), cx);
        assert_eq!(e.layout.leaves().len(), 2);
        assert_eq!(e.active.name, "zsh");

        // Now replace `zsh` in a fresh split with a modified file (empty pane history).
        e.delete_other_windows(cx);
        e.new_window_buffer(SplitAxis::Horizontal, cx);
        let right2 = e.selected_pane;
        e.active.path = Some(PathBuf::from("/tmp/dirty2.rs"));
        e.active.modified = true;
        let name2 = e.active.name.clone();

        // With empty history, close prompts KillBufferAndWindow.
        e.pane_header_close(right2, cx);
        assert!(matches!(
            e.minibuffer.as_ref().map(|m| &m.purpose),
            Some(MinibufferPurpose::Confirm(PendingAction::KillBufferAndWindow(n)))
                if *n == name2
        ));
        e.perform(PendingAction::KillBufferAndWindow(name2.clone()), cx);
        assert_eq!(e.layout.leaves().len(), 1);
        assert!(e.doc(&name2).is_none());
    });
}

#[gpui::test]
fn new_window_buffer_does_not_seed_history_with_cloned_buffer(cx: &mut gpui::TestAppContext) {
    use crate::editor::{Editor, make_document};

    crate::editor::test_context(cx);
    let ed = cx.new(Editor::new);
    ed.update(cx, |e, cx| {
        e.switch_to_doc(make_document("main.rs".into(), None, "code\n"));
        e.new_window_buffer(SplitAxis::Horizontal, cx);
        let left = e.layout.leaves()[0];
        let right = e.layout.leaves()[1];

        // Switch the left pane away from `main.rs` so `main.rs` is no longer displayed.
        e.select_pane(left, cx);
        e.switch_to_doc(make_document("other.rs".into(), None, "other\n"));

        // Closing the right pane's `[No Name]` buffer should collapse the split because
        // `main.rs` was only a transient split seed and never used in the right pane.
        e.pane_header_close(right, cx);
        assert_eq!(e.layout.leaves().len(), 1, "split should collapse");
        assert_eq!(e.active.name, "other.rs");
    });
}

#[test]
fn drop_zone_for_point_detects_all_four_edges() {
    use super::{DropZone, drop_zone_for_point};

    // Wide rectangle: normalized edge distances keep top/bottom accessible.
    let rect = Bounds::from_corners(point(px(100.), px(50.)), point(px(500.), px(250.)));
    assert_eq!(
        drop_zone_for_point(rect, point(px(120.), px(150.))),
        DropZone::Left
    );
    assert_eq!(
        drop_zone_for_point(rect, point(px(480.), px(150.))),
        DropZone::Right
    );
    assert_eq!(
        drop_zone_for_point(rect, point(px(300.), px(65.))),
        DropZone::Top
    );
    assert_eq!(
        drop_zone_for_point(rect, point(px(300.), px(235.))),
        DropZone::Bottom
    );
}

#[test]
fn window_layout_move_to_split_rearranges_two_and_three_panes() {
    use super::DropZone;

    // Start with horizontal split [0 | 1].
    let l = WindowLayout::Leaf(0).split(0, SplitAxis::Horizontal, 1, 0.5);

    // Move 0 onto Top of 1 -> vertical split [0 / 1].
    let l = l.move_to_split(0, 1, DropZone::Top);
    assert!(matches!(
        &l,
        WindowLayout::Split {
            axis: SplitAxis::Vertical,
            a,
            b,
            ..
        } if matches!(a.as_ref(), WindowLayout::Leaf(0))
            && matches!(b.as_ref(), WindowLayout::Leaf(1))
    ));

    // Move 0 onto Bottom of 1 -> vertical split [1 / 0].
    let l = l.move_to_split(0, 1, DropZone::Bottom);
    assert!(matches!(
        &l,
        WindowLayout::Split {
            axis: SplitAxis::Vertical,
            a,
            b,
            ..
        } if matches!(a.as_ref(), WindowLayout::Leaf(1))
            && matches!(b.as_ref(), WindowLayout::Leaf(0))
    ));

    // Move 0 onto Left of 1 -> horizontal split [0 | 1].
    let l = l.move_to_split(0, 1, DropZone::Left);
    assert!(matches!(
        &l,
        WindowLayout::Split {
            axis: SplitAxis::Horizontal,
            a,
            b,
            ..
        } if matches!(a.as_ref(), WindowLayout::Leaf(0))
            && matches!(b.as_ref(), WindowLayout::Leaf(1))
    ));

    // 3 panes: [0 | [1 / 2]] -> move 2 onto Left of 0 -> [[2 | 0] | 1].
    let three = l.split(1, SplitAxis::Vertical, 2, 0.5);
    let moved = three.move_to_split(2, 0, DropZone::Left);
    assert_eq!(moved.leaves(), vec![2, 0, 1]);
    assert!(matches!(
        &moved,
        WindowLayout::Split {
            axis: SplitAxis::Horizontal,
            a,
            b,
            ..
        } if matches!(b.as_ref(), WindowLayout::Leaf(1))
            && matches!(a.as_ref(), WindowLayout::Split { axis: SplitAxis::Horizontal, .. })
    ));

    // Dropping onto self is a no-op.
    let unchanged = moved.move_to_split(2, 2, DropZone::Right);
    assert_eq!(unchanged.leaves(), vec![2, 0, 1]);
}

#[gpui::test]
fn dragging_buffer_title_onto_another_pane_splits_on_release(cx: &mut gpui::TestAppContext) {
    use crate::editor::{DropZone, Editor, PaneDrag, make_document};

    crate::editor::test_context(cx);
    let ed = cx.new(Editor::new);
    ed.update(cx, |e, cx| {
        e.switch_to_doc(make_document("left.rs".into(), None, "left\n"));
        e.split_window(SplitAxis::Horizontal, cx);
        let left = e.layout.leaves()[0];
        let right = e.layout.leaves()[1];
        e.select_pane(right, cx);
        e.switch_to_doc(make_document("right.rs".into(), None, "right\n"));

        // Populate painted card bounds for left [0..400, 0..400] and right [400..800, 0..400].
        {
            let mut map = e.pane_card_bounds.borrow_mut();
            map.insert(
                left,
                Bounds::from_corners(point(px(0.), px(0.)), point(px(400.), px(400.))),
            );
            map.insert(
                right,
                Bounds::from_corners(point(px(400.), px(0.)), point(px(800.), px(400.))),
            );
        }

        // Drag `right` onto the Bottom half of `left`.
        let target = e.pane_drag_target_at(right, point(px(200.), px(360.)));
        assert_eq!(target, Some((left, DropZone::Bottom)));

        // Self-drop yields None.
        assert_eq!(
            e.pane_drag_target_at(right, point(px(600.), px(200.))),
            None
        );

        // Commit the drop: `left` on top, `right` on bottom, focus stays on `right`.
        e.move_pane_to_split(right, left, DropZone::Bottom, cx);
        assert_eq!(e.selected_pane, right);
        assert_eq!(e.active.name, "right.rs");
        assert!(matches!(
            &e.layout,
            WindowLayout::Split {
                axis: SplitAxis::Vertical,
                a,
                b,
                ..
            } if matches!(a.as_ref(), WindowLayout::Leaf(id) if *id == left)
                && matches!(b.as_ref(), WindowLayout::Leaf(id) if *id == right)
        ));

        // Escape cancels an active drag without touching layout.
        e.pane_drag = Some(PaneDrag {
            source_pane: right,
            origin: point(px(200.), px(220.)),
            cursor: point(px(200.), px(50.)),
            active: true,
            target: Some((left, DropZone::Top)),
        });
        let esc = gpui::Keystroke::parse("escape").unwrap();
        e.dispatch_keystroke(&esc, cx);
        assert!(e.pane_drag.is_none());
        assert_eq!(e.layout.leaves(), vec![left, right]);
    });
}

#[gpui::test]
fn minibuffer_new_file_and_term_open_in_right_panel(cx: &mut gpui::TestAppContext) {
    crate::editor::test_context(cx);
    let dir = std::env::temp_dir().join(format!(
        "macros-pane-right-split-test-{}",
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(&dir);
    let path_a = dir.join("alpha.rs");
    let path_b = dir.join("beta.rs");
    std::fs::write(&path_a, "fn a() {}\n").unwrap();

    let ed = cx.new(crate::editor::Editor::new);
    ed.update(cx, |e, cx| {
        e.switch_to_doc(crate::editor::make_document(
            "alpha.rs".into(),
            Some(path_a.clone()),
            "fn a() {}\n",
        ));
        let left = e.selected_pane;

        // Opening/creating a new file via the FindFile minibuffer splits horizontally
        // and focuses the new right-hand pane.
        e.open_minibuffer(
            "Find file: ",
            crate::editor::MinibufferPurpose::FindFile,
            &path_b.to_string_lossy(),
            cx,
        );
        e.mb_submit(cx);
        let leaves = e.layout.leaves();
        assert_eq!(leaves.len(), 2);
        assert_eq!(leaves[0], left);
        let right = leaves[1];
        assert_eq!(e.selected_pane, right);
        assert!(matches!(
            &e.layout,
            WindowLayout::Split {
                axis: SplitAxis::Horizontal,
                ..
            }
        ));

        // Re-opening a file already visible in the left pane focuses it instead of
        // creating a duplicate third split.
        e.prepare_right_split_for_file(&path_a.to_string_lossy(), cx);
        assert_eq!(e.layout.leaves().len(), 2);
        assert_eq!(e.selected_pane, left);

        // Creating a new terminal from minibuffer splits to the right of the active pane.
        assert!(crate::editor::Editor::is_new_term_command("term"));
        assert!(crate::editor::Editor::is_new_term_command("ansi-term"));
        e.split_right_for_minibuffer_open(cx);
        assert_eq!(e.layout.leaves().len(), 3);
        assert_eq!(e.layout.leaves()[1], e.selected_pane);

        // In a brand-new workspace tab showing `*welcome*`, opening the
        // first term/file reuses the placeholder pane without splitting.
        e.new_workspace_tab_with_action(crate::editor::NewBufferMenuAction::Welcome, cx);
        assert_eq!(e.layout.leaves().len(), 1);
        assert_eq!(e.active.name, "*welcome*");
        e.split_right_for_minibuffer_open(cx);
        assert_eq!(e.layout.leaves().len(), 1);
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn new_workspace_tab_honors_startup_buffer_setting(cx: &mut gpui::TestAppContext) {
    use crate::editor::{Editor, make_document};
    use crate::settings::{OptionValue, Settings};

    crate::editor::test_context(cx);
    let ed = cx.new(Editor::new);

    ed.update(cx, |e, cx| {
        e.switch_to_doc(make_document("main.rs".into(), None, "fn main() {}\n"));
        let initial_tabs = e.workspace_tabs.len();
        let main_ws_id = e.workspace_tabs[e.active_workspace_idx].id;

        // 1. Default ("empty"): calling `+` creates a new tab group showing
        //    a plain empty `[No Name]` buffer in fundamental mode; calling
        //    `+` again from `[No Name]` opens another tab with `[No Name]<2>`.
        e.new_workspace_tab(cx);
        assert_eq!(e.workspace_tabs.len(), initial_tabs + 1);
        assert_eq!(e.layout.leaves().len(), 1);
        assert_eq!(e.active.name, "[No Name]");
        assert_eq!(e.active.modes.major(), "fundamental");
        assert!(e.active.special.is_none());
        assert_eq!(e.active.buffer.len(), 0);
        assert!(!e.pane(0).unwrap().ephemeral_initial);
        assert!(e.is_reusable_empty_pane());

        e.new_workspace_tab(cx);
        assert_eq!(e.workspace_tabs.len(), initial_tabs + 2);
        assert_eq!(e.layout.leaves().len(), 1);
        assert_eq!(e.active.name, "[No Name]<2>");
        assert_eq!(e.active.modes.major(), "fundamental");
        assert_eq!(e.active.buffer.len(), 0);

        // 2. Legacy "welcome" value in `startup-buffer` falls back to empty
        //    (welcome is controlled by `show-welcome-screen` on launch).
        cx.global_mut::<Settings>()
            .set("startup-buffer".into(), OptionValue::Str("welcome".into()));
        e.switch_workspace_tab(main_ws_id, cx);
        e.new_workspace_tab(cx);
        assert_eq!(e.workspace_tabs.len(), initial_tabs + 3);
        assert_eq!(e.active.name, "[No Name]<3>");

        // 3. Explicit `NewBufferMenuAction::Welcome` still opens `*welcome*`,
        //    and calling `+` (now with "terminal") while on `*welcome*`
        //    reuses that placeholder workspace in place; calling `+` from a
        //    real buffer tab creates a new tab group with an ephemeral pane.
        e.switch_workspace_tab(main_ws_id, cx);
        e.new_workspace_tab_with_action(crate::editor::NewBufferMenuAction::Welcome, cx);
        assert_eq!(e.workspace_tabs.len(), initial_tabs + 4);
        assert_eq!(e.active.name, "*welcome*");
        assert_eq!(e.active.special.as_deref(), Some("welcome-mode"));
        assert!(!e.pane(0).unwrap().ephemeral_initial);

        cx.global_mut::<Settings>()
            .set("startup-buffer".into(), OptionValue::Str("terminal".into()));
        e.new_workspace_tab(cx);
        assert_eq!(e.workspace_tabs.len(), initial_tabs + 4);
        assert_eq!(e.layout.leaves().len(), 1);
        assert!(e.pane(0).unwrap().ephemeral_initial);

        e.switch_workspace_tab(main_ws_id, cx);
        e.new_workspace_tab(cx);
        assert_eq!(e.workspace_tabs.len(), initial_tabs + 5);
        assert_eq!(e.layout.leaves().len(), 1);
        assert!(e.pane(0).unwrap().ephemeral_initial);

        // 4. Explicit "scratch": calling `+` from a real buffer tab creates
        //    a new tab group showing `*scratch*`.
        cx.global_mut::<Settings>()
            .set("startup-buffer".into(), OptionValue::Str("scratch".into()));
        e.switch_workspace_tab(main_ws_id, cx);
        e.new_workspace_tab(cx);
        assert_eq!(e.workspace_tabs.len(), initial_tabs + 6);
        assert_eq!(e.layout.leaves().len(), 1);
        assert_eq!(e.active.name, "*scratch*");
        assert!(!e.pane(0).unwrap().ephemeral_initial);
    });
}

#[gpui::test]
fn pane_header_split_defaults_to_terminal_for_both_axes(cx: &mut gpui::TestAppContext) {
    use crate::editor::{Editor, make_document};
    use crate::settings::{OptionValue, Settings};

    crate::editor::test_context(cx);
    let ed = cx.new(Editor::new);

    for axis in [SplitAxis::Vertical, SplitAxis::Horizontal] {
        ed.update(cx, |e, cx| {
            e.delete_other_windows(cx);
            e.switch_to_doc(make_document("main.rs".into(), None, "fn main() {}\n"));
            let orig = e.selected_pane;

            // Default `split-action` ("term") splits, focuses the new pane, and marks it
            // ephemeral while dispatching `term` to replace the transient seed buffer.
            e.pane_header_split(orig, axis, cx);
            assert_eq!(e.layout.leaves().len(), 2);
            let new_id = e.layout.leaves()[1];
            assert_eq!(e.selected_pane, new_id, "new split pane is focused");
            assert!(
                e.pane(new_id).unwrap().ephemeral_initial,
                "new split pane is marked ephemeral for the dispatched terminal"
            );
        });
    }

    // Overriding `split-action` back to `"same"` restores cloning the current buffer.
    cx.update(|cx| {
        cx.global_mut::<Settings>()
            .set("split-action".into(), OptionValue::Str("same".into()));
    });
    ed.update(cx, |e, cx| {
        e.delete_other_windows(cx);
        let orig = e.selected_pane;
        e.pane_header_split(orig, SplitAxis::Vertical, cx);
        assert_eq!(e.layout.leaves().len(), 2);
        let new_id = e.layout.leaves()[1];
        assert_eq!(e.selected_pane, orig);
        assert!(!e.pane(new_id).unwrap().ephemeral_initial);
    });
}

#[gpui::test]
fn pane_header_split_on_sole_welcome_replaces_in_place_and_close_tab_spares_messages(
    cx: &mut gpui::TestAppContext,
) {
    use crate::editor::{Editor, make_document};

    crate::editor::test_context(cx);
    let ed = cx.new(Editor::new);

    ed.update(cx, |e, cx| {
        let mut welcome = make_document("*welcome*".into(), None, "Welcome\n");
        welcome.special = Some("welcome-mode".into());
        e.switch_to_doc(welcome);
        assert_eq!(e.layout.leaves().len(), 1);

        // Default split action ("term") on sole *welcome* marks the pane ephemeral
        // and dispatches in place instead of stranding *welcome* in a 2-pane split.
        let orig = e.selected_pane;
        e.pane_header_split(orig, SplitAxis::Horizontal, cx);
        assert_eq!(e.layout.leaves().len(), 1);
        assert!(e.pane(orig).unwrap().ephemeral_initial);

        // Closing a workspace tab showing *Messages* must preserve *Messages*.
        e.switch_to_doc(make_document("main.rs".into(), None, ""));
        e.new_workspace_tab(cx);
        let messages_ws_id = e.workspace_tabs[e.active_workspace_idx].id;
        e.switch_to_doc(make_document("*Messages*".into(), None, "log entry\n"));
        assert!(e.has_buffer("*Messages*"));
        e.close_workspace_tab(messages_ws_id, cx);
        assert!(
            e.has_buffer("*Messages*"),
            "closing a workspace tab should not kill *Messages*"
        );
    });
}

#[gpui::test]
fn switching_to_buffer_in_other_tab_group_shifts_instead_of_moving(cx: &mut gpui::TestAppContext) {
    use crate::editor::{Editor, make_document};
    use crate::script::{HelmCandidates, HelmSourceSpec};

    crate::editor::test_context(cx);
    let ed = cx.new(Editor::new);

    ed.update(cx, |e, cx| {
        // Single-tab, single-pane mode reports one "Default" tab group.
        e.switch_to_doc(make_document(
            "alpha.rs".into(),
            Some(std::path::PathBuf::from("/tmp/proj/src/alpha.rs")),
            "fn alpha() {}\n",
        ));
        let single = e.tab_group_snapshots();
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].label, "Default");
        assert!(single[0].active);
        assert!(single[0].buffers.contains(&"alpha.rs".to_string()));

        // Split Tab Group 1 into `alpha.rs` (pane 0) + `beta.rs` (pane 1).
        e.split_window(SplitAxis::Horizontal, cx);
        let pane_beta = e.layout.leaves()[1];
        e.select_pane(pane_beta, cx);
        e.switch_to_doc(make_document(
            "beta.rs".into(),
            Some(std::path::PathBuf::from("/tmp/proj/src/beta.rs")),
            "fn beta() {}\n",
        ));
        let ws1_id = e.workspace_tabs[e.active_workspace_idx].id;

        // Create Tab Group 2 showing `notes.md`.
        e.new_workspace_tab(cx);
        e.switch_to_doc(make_document(
            "notes.md".into(),
            Some(std::path::PathBuf::from("/tmp/docs/notes.md")),
            "# Notes\n",
        ));
        let ws2_id = e.workspace_tabs[e.active_workspace_idx].id;
        assert_ne!(ws1_id, ws2_id);

        let groups = e.tab_group_snapshots();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].id, ws1_id);
        assert_eq!(groups[0].label, "src");
        assert!(!groups[0].active);
        assert_eq!(groups[0].buffers, vec!["alpha.rs", "beta.rs"]);
        assert_eq!(groups[1].id, ws2_id);
        assert_eq!(groups[1].label, "notes.md");
        assert!(groups[1].active);
        assert_eq!(groups[1].buffers, vec!["notes.md"]);

        // Selecting `alpha.rs` (in Tab Group 1) via `switch_to_buffer` shifts
        // to Tab Group 1 and focuses `alpha.rs`'s pane — leaving Tab Group 2
        // untouched with `notes.md`.
        e.switch_to_buffer("alpha.rs", cx);
        assert_eq!(e.workspace_tabs[e.active_workspace_idx].id, ws1_id);
        assert_eq!(e.active.name, "alpha.rs");
        assert_eq!(e.layout.leaves().len(), 2);
        let ws2 = e.workspace_tabs.iter().find(|w| w.id == ws2_id).unwrap();
        assert_eq!(ws2.panes.len(), 1);
        assert_eq!(ws2.panes[0].buffer, "notes.md");

        // Selecting `notes.md` via Helm with `tab_group_id = Some(ws2_id)` shifts
        // cleanly back to Tab Group 2 without modifying Tab Group 1.
        let sources = crate::editor::helm::helm_sources_from_specs(vec![HelmSourceSpec {
            name: "notes.md".into(),
            candidates: HelmCandidates::Static(vec![("notes.md".into(), None)]),
            actions: vec![("Switch to buffer".into(), "switch-to-buffer".into())],
            preview: None,
            tab_group_id: Some(ws2_id),
        }]);
        e.helm_open("Helm: ".into(), sources, String::new(), cx);
        e.helm_accept(cx);
        assert_eq!(e.workspace_tabs[e.active_workspace_idx].id, ws2_id);
        assert_eq!(e.active.name, "notes.md");
        let ws1 = e.workspace_tabs.iter().find(|w| w.id == ws1_id).unwrap();
        assert_eq!(ws1.panes.len(), 2);

        // `switch_to_buffer_in_tab_group` on `beta.rs` inside Tab Group 1 shifts
        // directly to Tab Group 1 and focuses pane 1 (`beta.rs`).
        e.switch_to_buffer_in_tab_group(ws1_id, "beta.rs", cx);
        assert_eq!(e.workspace_tabs[e.active_workspace_idx].id, ws1_id);
        assert_eq!(e.active.name, "beta.rs");
        assert_eq!(e.selected_pane, pane_beta);

        // `switch_to_buffer_other_window` (`C-x 4 b`) still displays a buffer
        // in another window of the CURRENT tab group when explicitly requested.
        e.switch_to_buffer_other_window("notes.md", cx);
        assert_eq!(e.workspace_tabs[e.active_workspace_idx].id, ws1_id);
        assert_eq!(e.active.name, "notes.md");

        // Restore pane 0 to `alpha.rs` and verify `next_buffer` does not steal
        // `notes.md` from Tab Group 2 into Tab Group 1 when `ws1` has no
        // unattached buffers: first drop unattached buffers so only ws2's buffer
        // remains in `inactive`.
        e.switch_to_buffer_in_current_pane("alpha.rs", false, cx);
        e.inactive
            .retain(|d| d.name == "beta.rs" || d.name == "notes.md");
        e.select_pane(pane_beta, cx);
        e.next_buffer(cx);
        // `alpha.rs` is in ws1 (pane 0), so `next_buffer` rotates within ws1
        // rather than pulling `notes.md` from ws2.
        assert_eq!(e.workspace_tabs[e.active_workspace_idx].id, ws1_id);
        assert_ne!(e.active.name, "notes.md");

        // When switching to Tab Group 2 (`notes.md`) and calling `find_file` on
        // `alpha.rs`'s path (already visiting in Tab Group 1), it shifts to
        // Tab Group 1 without splitting Tab Group 2.
        e.switch_workspace_tab(ws2_id, cx);
        assert_eq!(e.layout.leaves().len(), 1);
        e.prepare_right_split_for_file("/tmp/proj/src/alpha.rs", cx);
        assert_eq!(
            e.layout.leaves().len(),
            1,
            "should not split Tab Group 2 when file is already open in Tab Group 1"
        );
        e.find_file("/tmp/proj/src/alpha.rs", cx);
        assert_eq!(e.workspace_tabs[e.active_workspace_idx].id, ws1_id);
        assert_eq!(e.active.name, "alpha.rs");
    });
}

#[gpui::test]
fn winner_history_and_session_restore_are_isolated_per_tab_group(cx: &mut gpui::TestAppContext) {
    use crate::editor::{Editor, make_document};

    crate::editor::test_context(cx);
    let ed = cx.new(Editor::new);

    ed.update(cx, |e, cx| {
        // Tab Group 1: `a.rs` split with `b.rs`.
        e.switch_to_doc(make_document(
            "a.rs".into(),
            Some(std::path::PathBuf::from("/tmp/p/a.rs")),
            "a\n",
        ));
        e.winner_observe(cx);
        e.split_window(SplitAxis::Horizontal, cx);
        let right = e.layout.leaves()[1];
        e.select_pane(right, cx);
        e.switch_to_doc(make_document(
            "b.rs".into(),
            Some(std::path::PathBuf::from("/tmp/p/b.rs")),
            "b\n",
        ));
        e.winner_observe(cx);
        let ws1_id = e.workspace_tabs[e.active_workspace_idx].id;

        // Tab Group 2: `c.rs` (single pane), then split vertically with `d.rs`.
        e.new_workspace_tab(cx);
        e.switch_to_doc(make_document(
            "c.rs".into(),
            Some(std::path::PathBuf::from("/tmp/p/c.rs")),
            "c\n",
        ));
        e.winner_observe(cx);
        e.split_window(SplitAxis::Vertical, cx);
        let bottom = e.layout.leaves()[1];
        e.select_pane(bottom, cx);
        e.switch_to_doc(make_document(
            "d.rs".into(),
            Some(std::path::PathBuf::from("/tmp/p/d.rs")),
            "d\n",
        ));
        e.winner_observe(cx);
        let ws2_id = e.workspace_tabs[e.active_workspace_idx].id;

        // Switch to Tab Group 1 and back to Tab Group 2; winner_observe must
        // NOT pollute Tab Group 2's history with Tab Group 1's layout.
        e.previous_workspace_tab(cx);
        assert_eq!(e.workspace_tabs[e.active_workspace_idx].id, ws1_id);
        e.winner_observe(cx);
        e.next_workspace_tab(cx);
        assert_eq!(e.workspace_tabs[e.active_workspace_idx].id, ws2_id);
        e.winner_observe(cx);

        // `winner_undo` in Tab Group 2 restores Tab Group 2's prior single-pane
        // `c.rs` layout — NOT Tab Group 1's `a.rs`/`b.rs` split.
        e.winner_undo(cx);
        assert_eq!(e.workspace_tabs[e.active_workspace_idx].id, ws2_id);
        assert_eq!(e.layout.leaves().len(), 1);
        assert_eq!(e.active.name, "c.rs");

        // `winner_redo` brings back Tab Group 2's vertical split (`c.rs` + `d.rs`).
        e.winner_redo(cx);
        assert_eq!(e.layout.leaves().len(), 2);

        // Session restore: snapshot all tab group layouts, collapse to 1 tab,
        // then restore both tab groups cleanly.
        let saved_groups: Vec<(bool, crate::script::LayoutSpec)> = e
            .workspace_tabs
            .iter()
            .enumerate()
            .map(|(i, ws)| {
                if i == e.active_workspace_idx {
                    (true, e.session_layout(&e.layout))
                } else {
                    // Switch briefly? No: publish_session already captures inactive tabs,
                    // and `set_tab_group_layouts` restores any Vec<(bool, LayoutSpec)>.
                    let _ = ws;
                    (
                        false,
                        crate::script::LayoutSpec::Split {
                            vertical: false,
                            ratio: 0.5,
                            a: Box::new(crate::script::LayoutSpec::Leaf {
                                buffer: "a.rs".into(),
                                path: "/tmp/p/a.rs".into(),
                                point: 0,
                                selected: false,
                            }),
                            b: Box::new(crate::script::LayoutSpec::Leaf {
                                buffer: "b.rs".into(),
                                path: "/tmp/p/b.rs".into(),
                                point: 0,
                                selected: true,
                            }),
                        },
                    )
                }
            })
            .collect();
        // `close_active_workspace_tab` kills buffers exclusive to Tab Group 2
        // (`c.rs`, `d.rs`), so re-open them via `inactive` (as `restore_file_buffers`
        // does on startup) before restoring both tab groups.
        e.close_active_workspace_tab(cx);
        assert_eq!(e.workspace_tabs.len(), 1);
        e.inactive.push(make_document(
            "c.rs".into(),
            Some(std::path::PathBuf::from("/tmp/p/c.rs")),
            "c\n",
        ));
        e.inactive.push(make_document(
            "d.rs".into(),
            Some(std::path::PathBuf::from("/tmp/p/d.rs")),
            "d\n",
        ));

        e.set_tab_group_layouts(saved_groups, cx);
        assert_eq!(e.workspace_tabs.len(), 2);
        assert_eq!(e.active_workspace_idx, 1);
        assert_eq!(e.layout.leaves().len(), 2);
        let restored = e.tab_group_snapshots();
        assert_eq!(restored.len(), 2);
        assert_eq!(restored[0].buffers, vec!["a.rs", "b.rs"]);
        assert!(!restored[0].active);
        assert_eq!(restored[1].buffers, vec!["c.rs", "d.rs"]);
        assert!(restored[1].active);
    });
}

#[gpui::test]
fn dired_file_tree_buffer_detection_matches_only_dired_sidebar(cx: &mut gpui::TestAppContext) {
    use crate::editor::{Editor, make_document, make_special_document};

    crate::editor::test_context(cx);
    let ed = cx.new(Editor::new);

    ed.update(cx, |e, _cx| {
        // Standard dired file-tree view buffer (`*dired-sidebar*` / `dired-sidebar-mode`).
        let sidebar = make_special_document("*dired-sidebar*".into(), "dired-sidebar-mode", "");
        assert!(super::is_dired_file_tree_doc(&sidebar));
        e.switch_to_doc(sidebar);
        assert!(e.pane_has_minimal_icon_only_header(e.selected_pane));
        assert_eq!(
            e.pane_tab_icon(e.selected_pane),
            crate::tab_icons::TabIcon::Folder
        );

        // Uniquified and host-prefixed variants also match.
        let uniquified = make_document("*dired-sidebar*<2>".into(), None, "");
        assert!(super::is_dired_file_tree_doc(&uniquified));
        let remote_named = make_document("devbox:*dired-sidebar*".into(), None, "");
        assert!(super::is_dired_file_tree_doc(&remote_named));

        // Flat dired (`*dired*`), ordinary source files, and other special buffers do NOT match.
        let flat_dired = make_special_document("*dired*".into(), "dired-mode", "");
        assert!(!super::is_dired_file_tree_doc(&flat_dired));
        let source_file = make_document("dired-sidebar.scm".into(), None, "");
        assert!(!super::is_dired_file_tree_doc(&source_file));
        let magit = make_special_document("*magit*".into(), "magit-status", "");
        assert!(!super::is_dired_file_tree_doc(&magit));
        let scratch = make_document("*scratch*".into(), None, "");
        assert!(!super::is_dired_file_tree_doc(&scratch));

        e.switch_to_doc(flat_dired);
        assert!(!e.pane_has_minimal_icon_only_header(e.selected_pane));
    });
}

#[gpui::test]
fn dired_file_tree_pane_header_renders_icon_and_close_button_only(cx: &mut gpui::TestAppContext) {
    use crate::editor::{Editor, make_document, make_special_document};
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent};

    crate::editor::test_context(cx);
    let (ed, vcx) = cx.add_window_view(|_w, cx| Editor::new(cx));

    let (sidebar_pane, main_pane) = ed.update(vcx, |e, cx| {
        // Seed a prior buffer in the left pane's history to mirror real
        // `dired-sidebar` splits and verify clicking `x` still collapses
        // the sidebar instead of restoring an old buffer into the narrow
        // file-tree column.
        e.switch_to_doc(make_document("notes.md".into(), None, "notes\n"));
        e.switch_to_doc(make_special_document(
            "*dired-sidebar*".into(),
            "dired-sidebar-mode",
            "src\n",
        ));
        let left = e.selected_pane;
        e.split_window_ratio(SplitAxis::Horizontal, 0.35, cx);
        let right = e
            .layout
            .leaves()
            .into_iter()
            .find(|&id| id != left)
            .unwrap();
        e.select_pane(right, cx);
        e.switch_to_doc(make_document("main.rs".into(), None, "fn main() {}\n"));
        cx.notify();
        (left, right)
    });
    vcx.update(|window, _| window.refresh());

    let (sidebar_card, main_card) = ed.read_with(vcx, |e, _| {
        let bounds = e.pane_card_bounds.borrow();
        (
            *bounds.get(&sidebar_pane).expect("sidebar card bounds"),
            *bounds.get(&main_pane).expect("main card bounds"),
        )
    });
    let click = |vcx: &mut gpui::VisualTestContext, pos| {
        vcx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: pos,
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        });
        vcx.simulate_event(MouseUpEvent {
            button: MouseButton::Left,
            position: pos,
            modifiers: Modifiers::default(),
            click_count: 1,
        });
    };

    let header_y = sidebar_card.top() + px(17.);

    // 1. Clicking the icon slot of `*dired-sidebar*` hits `pane-title-drag`
    //    (starts a pane drag candidate on `sidebar_pane`).
    vcx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: point(sidebar_card.left() + px(20.), header_y),
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    });
    ed.read_with(vcx, |e, _| {
        assert_eq!(e.selected_pane, sidebar_pane);
        assert_eq!(
            e.pane_drag.as_ref().map(|d| d.source_pane),
            Some(sidebar_pane),
            "icon-only title pill must still be present on the left of *dired-sidebar* header"
        );
    });
    vcx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: point(sidebar_card.left() + px(20.), header_y),
        modifiers: Modifiers::default(),
        click_count: 1,
    });

    // 2. Clicking where title text would normally sit on `*dired-sidebar*`
    //    (e.g. +70px from left) does NOT hit `pane-title-drag` because there
    //    is no title text — whereas on `main.rs` it DOES hit `pane-title-drag`.
    vcx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: point(sidebar_card.left() + px(70.), header_y),
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    });
    ed.read_with(vcx, |e, _| {
        assert!(
            e.pane_drag.is_none(),
            "*dired-sidebar* header must not render title bar text next to the icon"
        );
    });
    vcx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: point(sidebar_card.left() + px(70.), header_y),
        modifiers: Modifiers::default(),
        click_count: 1,
    });

    vcx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: point(main_card.left() + px(70.), main_card.top() + px(17.)),
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    });
    ed.read_with(vcx, |e, _| {
        assert_eq!(
            e.pane_drag.as_ref().map(|d| d.source_pane),
            Some(main_pane),
            "normal buffer header still renders title bar text inside its title pill"
        );
    });
    vcx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: point(main_card.left() + px(70.), main_card.top() + px(17.)),
        modifiers: Modifiers::default(),
        click_count: 1,
    });

    // 3. Clicking where the zoom / split-down / split-right icons would
    //    normally sit on `*dired-sidebar*`'s header must NOT zoom or split it.
    click(vcx, point(sidebar_card.right() - px(45.), header_y));
    click(vcx, point(sidebar_card.right() - px(70.), header_y));
    click(vcx, point(sidebar_card.right() - px(95.), header_y));
    ed.read_with(vcx, |e, _| {
        assert_eq!(
            e.layout.leaves().len(),
            2,
            "*dired-sidebar* header must not render split buttons"
        );
        assert_eq!(
            e.zoomed_pane(),
            None,
            "*dired-sidebar* header must not render a zoom button"
        );
        assert!(e.doc("*dired-sidebar*").is_some());
    });

    // 4. Clicking the top-right `x` close button on `*dired-sidebar*` closes
    //    the file tree buffer and collapses its pane, leaving `main.rs`.
    click(vcx, point(sidebar_card.right() - px(20.), header_y));
    ed.read_with(vcx, |e, _| {
        assert_eq!(
            e.layout.leaves(),
            vec![main_pane],
            "clicking the top-right x must collapse the *dired-sidebar* pane"
        );
        assert!(e.doc("*dired-sidebar*").is_none());
        assert_eq!(e.active.name, "main.rs");
        assert!(e.doc("notes.md").is_some());
    });
}

#[gpui::test]
fn pane_header_zoom_expands_full_frame_and_toggles_back(cx: &mut gpui::TestAppContext) {
    use crate::editor::{Editor, make_document};

    crate::editor::test_context(cx);
    let (ed, vcx) = cx.add_window_view(|_w, cx| Editor::new(cx));

    // Single pane: toggling zoom is a no-op.
    ed.update(vcx, |e, cx| {
        e.switch_to_doc(make_document("left.rs".into(), None, "left\n"));
        let solo = e.selected_pane;
        e.pane_header_toggle_zoom(solo, cx);
        assert_eq!(e.zoomed_pane(), None);
    });

    // Split horizontally with a custom ratio (0.35 / 0.65).
    let (left_id, right_id) = ed.update(vcx, |e, cx| {
        e.split_window_ratio(SplitAxis::Horizontal, 0.35, cx);
        let leaves = e.layout.leaves();
        let left = leaves[0];
        let right = leaves[1];
        e.select_pane(right, cx);
        e.switch_to_doc(make_document("right.rs".into(), None, "right\n"));
        e.select_pane(left, cx);
        (left, right)
    });
    vcx.update(|window, _| window.refresh());

    let (initial_left, initial_right, full_width) = ed.read_with(vcx, |e, _| {
        let cards = e.pane_card_bounds.borrow();
        let b_left = *cards.get(&left_id).expect("left card painted");
        let b_right = *cards.get(&right_id).expect("right card painted");
        let total = f32::from(b_right.right()) - f32::from(b_left.left());
        (b_left, b_right, total)
    });
    assert!(f32::from(initial_right.size.width) < full_width - 20.0);

    // Zoom the right pane (even though left was selected).
    ed.update(vcx, |e, cx| {
        e.pane_header_toggle_zoom(right_id, cx);
    });
    vcx.update(|window, _| window.refresh());

    ed.read_with(vcx, |e, _| {
        assert_eq!(e.zoomed_pane(), Some(right_id));
        assert_eq!(e.selected_pane, right_id);
        assert_eq!(e.active.name, "right.rs");
        // Underlying split tree and panes remain intact.
        assert_eq!(e.layout.leaves(), vec![left_id, right_id]);
        assert_eq!(e.panes.len(), 2);

        let cards = e.pane_card_bounds.borrow();
        assert!(!cards.contains_key(&left_id), "hidden pane cleared");
        let zoomed_bounds = *cards.get(&right_id).expect("zoomed card painted");
        assert!(
            (f32::from(zoomed_bounds.size.width) - full_width).abs() < 2.0,
            "zoomed width {:?} should fill frame width {full_width}",
            zoomed_bounds.size.width
        );
        // Clicks in the left half of the frame hit the zoomed pane, not hidden left_id.
        let left_center = point(
            px((f32::from(initial_left.left()) + f32::from(initial_left.right())) * 0.5),
            px((f32::from(initial_left.top()) + f32::from(initial_left.bottom())) * 0.5),
        );
        assert_eq!(e.pane_at_position(left_center), Some(right_id));
        assert_eq!(e.pane_drag_target_at(right_id, left_center), None);
    });

    // Clicking zoom again restores the original split layout and ratio.
    ed.update(vcx, |e, cx| {
        e.pane_header_toggle_zoom(right_id, cx);
    });
    vcx.update(|window, _| window.refresh());

    ed.read_with(vcx, |e, _| {
        assert_eq!(e.zoomed_pane(), None);
        assert_eq!(e.selected_pane, right_id);
        assert!(
            matches!(e.layout, WindowLayout::Split { ratio, .. } if (ratio - 0.35).abs() < 1e-6),
            "split ratio preserved across zoom/unzoom"
        );
        let cards = e.pane_card_bounds.borrow();
        let restored_left = *cards.get(&left_id).expect("left card restored");
        let restored_right = *cards.get(&right_id).expect("right card restored");
        assert!(
            (f32::from(restored_left.size.width) - f32::from(initial_left.size.width)).abs() < 2.0
        );
        assert!(
            (f32::from(restored_right.size.width) - f32::from(initial_right.size.width)).abs()
                < 2.0
        );
    });
}

#[gpui::test]
fn pane_zoom_is_scoped_per_tab_group_and_clears_on_layout_changes(cx: &mut gpui::TestAppContext) {
    use crate::editor::{Editor, make_document};

    crate::editor::test_context(cx);
    let ed = cx.new(Editor::new);

    ed.update(cx, |e, cx| {
        // Tab Group 1: split `a.rs` | `b.rs`, zoom `b.rs`.
        e.switch_to_doc(make_document("a.rs".into(), None, "a\n"));
        e.split_window(SplitAxis::Horizontal, cx);
        let pane_a = e.layout.leaves()[0];
        let pane_b = e.layout.leaves()[1];
        e.select_pane(pane_b, cx);
        e.switch_to_doc(make_document("b.rs".into(), None, "b\n"));
        let ws1_id = e.workspace_tabs[e.active_workspace_idx].id;

        e.pane_header_toggle_zoom(pane_b, cx);
        assert_eq!(e.zoomed_pane(), Some(pane_b));

        // Tab Group 2: fresh splits start unzoomed without affecting Tab Group 1.
        e.new_workspace_tab(cx);
        e.switch_to_doc(make_document("c.rs".into(), None, "c\n"));
        e.split_window(SplitAxis::Vertical, cx);
        let pane_c = e.layout.leaves()[0];
        let pane_d = e.layout.leaves()[1];
        e.select_pane(pane_d, cx);
        e.switch_to_doc(make_document("d.rs".into(), None, "d\n"));
        let ws2_id = e.workspace_tabs[e.active_workspace_idx].id;
        assert_eq!(e.zoomed_pane(), None);

        // Switching back to Tab Group 1 preserves its zoomed pane.
        e.switch_workspace_tab(ws1_id, cx);
        assert_eq!(e.zoomed_pane(), Some(pane_b));
        assert_eq!(e.selected_pane, pane_b);

        // Tab Group 2 can independently zoom `c.rs`.
        e.switch_workspace_tab(ws2_id, cx);
        e.pane_header_toggle_zoom(pane_c, cx);
        assert_eq!(e.zoomed_pane(), Some(pane_c));

        // Switching back to Tab Group 1 still shows `pane_b` zoomed.
        e.switch_workspace_tab(ws1_id, cx);
        assert_eq!(e.zoomed_pane(), Some(pane_b));

        // Focusing another pane in Tab Group 1 unzooms so the focused pane is visible.
        e.select_pane(pane_a, cx);
        assert_eq!(e.zoomed_pane(), None);
        assert_eq!(e.selected_pane, pane_a);

        // Splitting while zoomed unzooms so the new split is immediately visible.
        e.pane_header_toggle_zoom(pane_a, cx);
        assert_eq!(e.zoomed_pane(), Some(pane_a));
        e.split_window(SplitAxis::Vertical, cx);
        assert_eq!(e.zoomed_pane(), None);
        assert_eq!(e.layout.leaves().len(), 3);

        // Deleting the zoomed pane clears zoom cleanly.
        e.pane_header_toggle_zoom(pane_a, cx);
        assert_eq!(e.zoomed_pane(), Some(pane_a));
        e.delete_window(cx);
        assert_eq!(e.zoomed_pane(), None);
        assert_eq!(e.layout.leaves().len(), 2);

        // Tab Group 2's zoom state remained untouched throughout.
        e.switch_workspace_tab(ws2_id, cx);
        assert_eq!(e.zoomed_pane(), Some(pane_c));
    });
}

#[gpui::test]
fn pane_header_zoom_button_click_and_tooltip_render_cleanly(cx: &mut gpui::TestAppContext) {
    use crate::editor::{Editor, make_document};
    use crate::settings::{OptionValue, Settings};
    use gpui::{
        Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput,
    };

    crate::editor::test_context(cx);
    let (ed, vcx) = cx.add_window_view(|_w, cx| Editor::new(cx));

    let (left_id, right_id) = ed.update(vcx, |e, cx| {
        e.switch_to_doc(make_document("left.rs".into(), None, "left\n"));
        e.split_window(SplitAxis::Horizontal, cx);
        let leaves = e.layout.leaves();
        let left = leaves[0];
        let right = leaves[1];
        e.select_pane(right, cx);
        e.switch_to_doc(make_document("right.rs".into(), None, "right\n"));
        (left, right)
    });
    vcx.update(|window, _| window.refresh());

    // Locate the zoom button in `right_id`'s header:
    // Header has pr(10), actions has 4x 22px buttons with 2px gaps:
    // [split-right][gap 2][split-down][gap 2][zoom][gap 2][close]
    // Close button center is ~21px from right edge; zoom button center is ~45px from right edge.
    let zoom_btn_pos = ed.read_with(vcx, |e, _| {
        let b = *e.pane_card_bounds.borrow().get(&right_id).unwrap();
        point(b.right() - px(45.), b.top() + px(17.))
    });

    // Hover over the zoom button and advance past tooltip delay to exercise IconTooltip render.
    vcx.update(|window, cx| {
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: zoom_btn_pos,
                modifiers: Modifiers::default(),
                pressed_button: None,
            }),
            cx,
        );
    });
    vcx.background_executor
        .advance_clock(super::PANE_ICON_TOOLTIP_DELAY + std::time::Duration::from_millis(50));
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());

    // Click the zoom button -> zooms `right_id`.
    let click = |vcx: &mut gpui::VisualTestContext, pos: gpui::Point<gpui::Pixels>| {
        vcx.update(|window, cx| {
            window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    position: pos,
                    modifiers: Modifiers::default(),
                    button: MouseButton::Left,
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            window.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    position: pos,
                    modifiers: Modifiers::default(),
                    button: MouseButton::Left,
                    click_count: 1,
                }),
                cx,
            );
        });
        vcx.run_until_parked();
        vcx.update(|window, _| window.refresh());
    };

    click(vcx, zoom_btn_pos);
    ed.read_with(vcx, |e, _| {
        assert_eq!(e.zoomed_pane(), Some(right_id));
        assert!(!e.pane_card_bounds.borrow().contains_key(&left_id));
    });

    // Exercise non-glass tooltip rendering on the zoomed button ("Unzoom").
    vcx.update(|_window, cx| {
        cx.global_mut::<Settings>()
            .set("liquid-glass".into(), OptionValue::Bool(false));
    });
    vcx.update(|window, cx| {
        window.dispatch_event(
            PlatformInput::MouseMove(MouseMoveEvent {
                position: zoom_btn_pos,
                modifiers: Modifiers::default(),
                pressed_button: None,
            }),
            cx,
        );
    });
    vcx.background_executor
        .advance_clock(super::PANE_ICON_TOOLTIP_DELAY + std::time::Duration::from_millis(50));
    vcx.run_until_parked();
    vcx.update(|window, _| window.refresh());

    // Click the zoom button again -> unzooms back to both panes.
    click(vcx, zoom_btn_pos);
    ed.read_with(vcx, |e, _| {
        assert_eq!(e.zoomed_pane(), None);
        let cards = e.pane_card_bounds.borrow();
        assert!(cards.contains_key(&left_id));
        assert!(cards.contains_key(&right_id));
    });
}

#[gpui::test]
fn pane_header_split_with_action_creates_requested_buffer_types(cx: &mut gpui::TestAppContext) {
    use crate::editor::{Editor, NewBufferMenuAction, make_document};

    crate::editor::test_context(cx);
    let ed = cx.new(Editor::new);
    ed.update(cx, |e, cx| {
        // Sole `*welcome*` is replaced in place rather than stranding it beside a split.
        e.switch_to_doc(crate::editor::make_special_document(
            "*welcome*".into(),
            "welcome-mode",
            "",
        ));
        let solo = e.selected_pane;
        e.pane_header_split_with_action(
            solo,
            SplitAxis::Horizontal,
            NewBufferMenuAction::NewGridBuffer,
            cx,
        );
        assert_eq!(e.layout.leaves().len(), 1);
        assert_eq!(e.active.name, "[Spreadsheet]");

        // Splitting a normal buffer opens the requested type in a new pane.
        e.switch_to_doc(make_document("main.rs".into(), None, "fn main() {}\n"));
        let orig = e.selected_pane;

        e.pane_header_split_with_action(
            orig,
            SplitAxis::Horizontal,
            NewBufferMenuAction::NewEmptyBuffer,
            cx,
        );
        assert_eq!(e.layout.leaves().len(), 2);
        assert_eq!(e.active.name, "[No Name]");

        let second = e.selected_pane;
        e.pane_header_split_with_action(
            second,
            SplitAxis::Vertical,
            NewBufferMenuAction::NewProseBuffer,
            cx,
        );
        assert_eq!(e.layout.leaves().len(), 3);
        assert_eq!(e.active.name, "untitled.md");
        assert!(e.active.prose.is_some());

        let third = e.selected_pane;
        e.pane_header_split_with_action(
            third,
            SplitAxis::Horizontal,
            NewBufferMenuAction::Scratch,
            cx,
        );
        assert_eq!(e.layout.leaves().len(), 4);
        assert_eq!(e.active.name, "*scratch*");

        // Original pane still shows `main.rs`.
        assert_eq!(e.pane(orig).unwrap().buffer, "main.rs");
        assert_eq!(e.workspace_tabs.len(), 1);
    });
}

#[gpui::test]
fn closing_buffers_cascades_pane_then_tab_group_then_quits_without_special_fallbacks(
    cx: &mut gpui::TestAppContext,
) {
    use crate::editor::{Editor, make_document};

    crate::editor::test_context(cx);
    let quit_count = |cx: &mut gpui::TestAppContext| cx.read(crate::workspace::test_app_quit_count);
    let base_quits = quit_count(cx);

    let ed = cx.new(Editor::new);
    ed.update(cx, |e, cx| {
        // Tab group 1: `a.rs` | `b.rs` (where `b.rs`'s pane previously visited `*scratch*`
        // and `*Messages*`, so special buffers sit in both pane history and `inactive`).
        e.switch_to_doc(make_document("a.rs".into(), None, "fn a() {}\n"));
        e.echo("seed messages", cx);
        e.split_window(SplitAxis::Horizontal, cx);
        let right = e.layout.leaves()[1];
        e.select_pane(right, cx);
        e.switch_to_buffer("*scratch*", cx);
        e.switch_to_buffer("*Messages*", cx);
        e.switch_to_doc(make_document("b.rs".into(), None, "fn b() {}\n"));

        // Tab group 2: sole pane `c.rs` (started on `*scratch*` so only `*scratch*`
        // sits in its pane history — no other real buffer in this tab group).
        e.new_workspace_tab_with_action(super::NewBufferMenuAction::Scratch, cx);
        e.switch_to_doc(make_document("c.rs".into(), None, "fn c() {}\n"));
        assert_eq!(e.workspace_tabs.len(), 2);

        // 1. Clicking pane "x" on Tab group 2's sole pane closes Tab group 2 and
        //    switches back to Tab group 1 instead of showing `*scratch*` / `*Messages*`.
        let tab2_pane = e.selected_pane;
        e.pane_header_close(tab2_pane, cx);
        assert_eq!(e.workspace_tabs.len(), 1, "tab group 2 should close");
        assert!(e.doc("c.rs").is_none());
        assert_eq!(e.layout.leaves().len(), 2);
        assert_ne!(e.active.name, "*scratch*");
        assert_ne!(e.active.name, "*Messages*");

        // 2. Clicking pane "x" on `b.rs` in Tab group 1 skips `*scratch*` / `*Messages*`
        //    in its pane history and collapses the split pane instead.
        e.pane_header_close(right, cx);
        assert_eq!(e.layout.leaves().len(), 1, "split pane should collapse");
        assert_eq!(e.active.name, "a.rs");
        assert!(e.doc("b.rs").is_none());
    });
    cx.run_until_parked();
    assert_eq!(
        quit_count(cx),
        base_quits,
        "must not quit while a.rs is still open"
    );

    // 3. Clicking pane "x" on the last remaining buffer (`a.rs`) in the last tab
    //    group closes Macros instead of dropping into `*scratch*` / `*Messages*`.
    ed.update(cx, |e, cx| {
        let last_pane = e.selected_pane;
        e.pane_header_close(last_pane, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        quit_count(cx),
        base_quits + 1,
        "closing the last buffer in the last tab group must quit Macros"
    );
}

#[gpui::test]
fn closing_special_or_last_tab_group_quits_instead_of_toggling_scratch_and_messages(
    cx: &mut gpui::TestAppContext,
) {
    use crate::editor::{Editor, make_document};

    crate::editor::test_context(cx);
    let quit_count = |cx: &mut gpui::TestAppContext| cx.read(crate::workspace::test_app_quit_count);

    // 1. Even if the user explicitly opens `*scratch*` or `*Messages*` as the only
    //    buffer, clicking close quits Macros instead of toggling between them.
    let base_quits = quit_count(cx);
    let ed = cx.new(Editor::new);
    ed.update(cx, |e, cx| {
        e.echo("log entry", cx);
        e.switch_to_buffer("*scratch*", cx);
        assert!(e.has_buffer("*Messages*"));
        let pane = e.selected_pane;
        e.pane_header_close(pane, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        quit_count(cx),
        base_quits + 1,
        "closing *scratch* with no real buffers must quit instead of switching to *Messages*"
    );

    // 2. Clicking the titlebar tab "x" on the sole remaining workspace tab closes Macros.
    let base_quits = quit_count(cx);
    let ed2 = cx.new(Editor::new);
    ed2.update(cx, |e, cx| {
        e.switch_to_doc(make_document("only.rs".into(), None, "fn main() {}\n"));
        let only_tab_id = e.workspace_tabs[e.active_workspace_idx].id;
        e.close_workspace_tab(only_tab_id, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        quit_count(cx),
        base_quits + 1,
        "closing the sole workspace tab must quit Macros"
    );

    // 3. Clicking the titlebar single-pane buffer tab "x" on the last real buffer quits Macros.
    let base_quits = quit_count(cx);
    let ed3 = cx.new(Editor::new);
    ed3.update(cx, |e, cx| {
        e.switch_to_doc(make_document("solo.rs".into(), None, "fn main() {}\n"));
        let tabs = e.titlebar_tabs();
        assert_eq!(tabs.len(), 1);
        let target = tabs[0].target.clone();
        e.titlebar_tab_close(&target, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        quit_count(cx),
        base_quits + 1,
        "closing the last single-pane titlebar tab must quit Macros"
    );
}

#[gpui::test]
fn modified_buffer_confirm_closes_tab_group_on_save_or_discard(cx: &mut gpui::TestAppContext) {
    use crate::editor::{
        CloseConfirmAction, Editor, MinibufferPurpose, PendingAction, make_document,
    };

    crate::editor::test_context(cx);
    let tmp = std::env::temp_dir().join(format!("macros-tab-close-confirm-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let dirty_a = tmp.join("dirty_a.rs");
    let dirty_b = tmp.join("dirty_b.rs");
    std::fs::write(&dirty_a, "orig a\n").unwrap();
    std::fs::write(&dirty_b, "orig b\n").unwrap();

    let ed = cx.new(Editor::new);
    ed.update(cx, |e, cx| {
        e.switch_to_doc(make_document("keep.rs".into(), None, "keep\n"));

        // Tab group 2: modified `dirty_a.rs` (sole real buffer in Tab group 2).
        // Closing via pane "x" prompts, then Discard closes Tab group 2 and
        // returns to `keep.rs`.
        e.new_workspace_tab_with_action(super::NewBufferMenuAction::Scratch, cx);
        let mut da = make_document("dirty_a.rs".into(), Some(dirty_a.clone()), "edited a\n");
        da.modified = true;
        e.switch_to_doc(da);
        let pane2 = e.selected_pane;
        e.pane_header_close(pane2, cx);
        assert!(matches!(
            e.minibuffer.as_ref().map(|m| &m.purpose),
            Some(MinibufferPurpose::Confirm(PendingAction::CloseActiveBuffer(n)))
                if n == "dirty_a.rs"
        ));
        e.close_confirm_pick(CloseConfirmAction::DiscardAndClose, cx);
        assert_eq!(e.workspace_tabs.len(), 1);
        assert_eq!(e.active.name, "keep.rs");
        assert!(e.doc("dirty_a.rs").is_none());
        assert_eq!(std::fs::read_to_string(&dirty_a).unwrap(), "orig a\n");

        // Tab group 2 again: modified `dirty_b.rs`. Closing via tab "x" prompts, then
        // Save and Close saves to disk, closes Tab group 2, and returns to `keep.rs`.
        e.new_workspace_tab_with_action(super::NewBufferMenuAction::Scratch, cx);
        let tab2_id = e.workspace_tabs[e.active_workspace_idx].id;
        let mut db = make_document("dirty_b.rs".into(), Some(dirty_b.clone()), "saved b\n");
        db.modified = true;
        e.switch_to_doc(db);
        e.close_workspace_tab(tab2_id, cx);
        assert!(matches!(
            e.minibuffer.as_ref().map(|m| &m.purpose),
            Some(MinibufferPurpose::Confirm(PendingAction::CloseWorkspaceTabBuffer { name, tab_id }))
                if name == "dirty_b.rs" && *tab_id == tab2_id
        ));
        e.close_confirm_pick(CloseConfirmAction::SaveAndClose, cx);
        assert_eq!(e.workspace_tabs.len(), 1);
        assert_eq!(e.active.name, "keep.rs");
        assert!(e.doc("dirty_b.rs").is_none());
        assert_eq!(std::fs::read_to_string(&dirty_b).unwrap(), "saved b\n");
    });

    let _ = std::fs::remove_dir_all(&tmp);
}

#[gpui::test]
fn closing_last_buffer_in_one_of_two_windows_closes_only_that_window(
    cx: &mut gpui::TestAppContext,
) {
    use crate::editor::{Editor, make_document};
    use crate::workspace::Workspace;

    crate::editor::test_context(cx);
    let quit_count = |cx: &mut gpui::TestAppContext| cx.read(crate::workspace::test_app_quit_count);
    let base_quits = quit_count(cx);

    let w1 = cx.add_window(|_, cx| {
        let editor = cx.new(Editor::new);
        Workspace::new(editor, cx)
    });
    let w2 = cx.add_window(|_, cx| {
        let editor = cx.new(Editor::new);
        Workspace::new(editor, cx)
    });

    w1.update(cx, |ws, _, cx| {
        ws.editor().update(cx, |e, _| {
            e.switch_to_doc(make_document("win1.rs".into(), None, "fn one() {}\n"));
        });
    })
    .unwrap();
    w2.update(cx, |ws, _, cx| {
        ws.editor().update(cx, |e, _| {
            e.switch_to_doc(make_document("win2.rs".into(), None, "fn two() {}\n"));
        });
    })
    .unwrap();

    assert_eq!(cx.read(crate::workspace::workspace_window_count), 2);

    // Closing the sole buffer in Window 1 closes only Window 1; Macros stays running.
    w1.update(cx, |ws, _, cx| {
        ws.editor().update(cx, |e, cx| {
            let pane = e.selected_pane;
            e.pane_header_close(pane, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        quit_count(cx),
        base_quits,
        "closing Window 1's last buffer must not quit Macros while Window 2 is open"
    );
    assert_eq!(
        cx.read(crate::workspace::workspace_window_count),
        1,
        "Window 1 should have closed, leaving Window 2"
    );

    // Now closing the sole buffer in Window 2 (the last remaining window) quits Macros.
    w2.update(cx, |ws, _, cx| {
        ws.editor().update(cx, |e, cx| {
            let pane = e.selected_pane;
            e.pane_header_close(pane, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        quit_count(cx),
        base_quits + 1,
        "closing the last buffer in the last window must quit Macros"
    );
}
