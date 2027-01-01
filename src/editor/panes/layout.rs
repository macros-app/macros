//! Pure binary split-layout tree ([`WindowLayout`]) and pane drop-zone geometry.

use std::collections::HashMap;

use gpui::{Bounds, Pixels, Point, point};

use super::super::DropZone;

/// The axis a split divides its area along.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SplitAxis {
    /// Side by side (split right, `C-x 3`): children share the width.
    Horizontal,
    /// Stacked (split below, `C-x 2`): children share the height.
    Vertical,
}

impl SplitAxis {
    /// From the `vertical` flag of a [`LayoutSpec`] (`true` = stacked).
    pub(in crate::editor) fn from_vertical(vertical: bool) -> Self {
        if vertical {
            Self::Vertical
        } else {
            Self::Horizontal
        }
    }

    /// Whether this is the stacked axis (the [`LayoutSpec`] `vertical` flag).
    pub(in crate::editor) fn is_vertical(self) -> bool {
        self == Self::Vertical
    }
}

/// Which child of a [`WindowLayout::Split`] a path step descends into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Child {
    A,
    B,
}

/// The split layout: a binary tree whose leaves are pane ids. `ratio` is the
/// fraction of the split's extent given to child `a` (the other gets `1 - ratio`);
/// resize commands nudge it.
pub(in crate::editor) enum WindowLayout {
    Leaf(usize),
    Split {
        axis: SplitAxis,
        /// Fraction `[0.1, 0.9]` of the area given to `a`.
        ratio: f32,
        /// Explicit creation ratio when split with a non-50/50 default (e.g. a
        /// narrow sidebar at `0.2`). `None` means balanced along `axis`
        /// (`na / (na + nb)`, i.e. `0.5` for two panes).
        default_ratio: Option<f32>,
        a: Box<WindowLayout>,
        b: Box<WindowLayout>,
    },
}

/// Determine which edge (`Left`, `Right`, `Top`, or `Bottom`) of `bounds` is
/// closest to `pos` in normalized `[0, 1] × [0, 1]` coordinates so tall narrow
/// and wide short panes split evenly across all four directions.
pub(in crate::editor) fn drop_zone_for_point(
    bounds: Bounds<Pixels>,
    pos: Point<Pixels>,
) -> DropZone {
    let w = f32::from(bounds.size.width).max(1.0);
    let h = f32::from(bounds.size.height).max(1.0);
    let nx = ((f32::from(pos.x) - f32::from(bounds.left())) / w).clamp(0.0, 1.0);
    let ny = ((f32::from(pos.y) - f32::from(bounds.top())) / h).clamp(0.0, 1.0);
    let d_left = nx;
    let d_right = 1.0 - nx;
    let d_top = ny;
    let d_bottom = 1.0 - ny;
    let min_x = d_left.min(d_right);
    let min_y = d_top.min(d_bottom);
    if min_x <= min_y {
        if d_left <= d_right {
            DropZone::Left
        } else {
            DropZone::Right
        }
    } else if d_top <= d_bottom {
        DropZone::Top
    } else {
        DropZone::Bottom
    }
}

/// Bounding box of a set of rects, or `None` if empty.
pub(in crate::editor) fn union_bounds(rects: &[Bounds<Pixels>]) -> Option<Bounds<Pixels>> {
    let first = *rects.first()?;
    let mut left = first.left();
    let mut top = first.top();
    let mut right = first.right();
    let mut bottom = first.bottom();
    for r in &rects[1..] {
        left = left.min(r.left());
        top = top.min(r.top());
        right = right.max(r.right());
        bottom = bottom.max(r.bottom());
    }
    Some(Bounds::from_corners(point(left, top), point(right, bottom)))
}

/// A direction for window motion (`C-w h/j/k/l`, `windmove-*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Dir {
    Left,
    Down,
    Up,
    Right,
}

/// A pane's rectangle in layout units: `(left, top, right, bottom)` within the
/// unit square — computed from the split tree alone, so it never depends on
/// what was last painted.
pub(in crate::editor) type URect = (f32, f32, f32, f32);

impl WindowLayout {
    /// Whether this subtree contains pane `id`.
    pub(in crate::editor) fn contains(&self, id: usize) -> bool {
        match self {
            WindowLayout::Leaf(x) => *x == id,
            WindowLayout::Split { a, b, .. } => a.contains(id) || b.contains(id),
        }
    }

    /// In-order list of pane ids (left-to-right / top-to-bottom) — the
    /// `other-window` cycle order.
    pub(in crate::editor) fn leaves(&self) -> Vec<usize> {
        let mut out = Vec::new();
        self.collect_leaves(&mut out);
        out
    }

    fn collect_leaves(&self, out: &mut Vec<usize>) {
        match self {
            WindowLayout::Leaf(id) => out.push(*id),
            WindowLayout::Split { a, b, .. } => {
                a.collect_leaves(out);
                b.collect_leaves(out);
            }
        }
    }

    /// Nudge the ratio of the deepest `axis`-matching split on the path to
    /// `pane`, enlarging the side that contains it by `delta`. Returns whether a
    /// matching split was found.
    pub(in crate::editor) fn resize(&mut self, pane: usize, axis: SplitAxis, delta: f32) -> bool {
        let WindowLayout::Split {
            axis: own,
            ratio,
            a,
            b,
            ..
        } = self
        else {
            return false;
        };
        let in_a = a.contains(pane);
        let child = if in_a { a } else { b };
        // Prefer a deeper matching split; otherwise adjust this one.
        if child.resize(pane, axis, delta) {
            return true;
        }
        if *own == axis {
            let signed = if in_a { delta } else { -delta };
            *ratio = (*ratio + signed).clamp(0.1, 0.9);
            true
        } else {
            false
        }
    }

    /// The subtree at `path` (a sequence of child descents from the root), or
    /// `None` if the path doesn't lead to a node.
    pub(in crate::editor) fn node_at(&self, path: &[Child]) -> Option<&WindowLayout> {
        match path.split_first() {
            None => Some(self),
            Some((&child, rest)) => match self {
                WindowLayout::Split { a, b, .. } => match child {
                    Child::A => a.node_at(rest),
                    Child::B => b.node_at(rest),
                },
                WindowLayout::Leaf(_) => None,
            },
        }
    }

    /// Set the ratio of the Split node at `path` (clamped). Returns whether it
    /// hit a Split there.
    pub(in crate::editor) fn set_ratio_at(&mut self, path: &[Child], new_ratio: f32) -> bool {
        match (path.split_first(), self) {
            (None, WindowLayout::Split { ratio, .. }) => {
                *ratio = new_ratio.clamp(0.1, 0.9);
                true
            }
            (Some((&child, rest)), WindowLayout::Split { a, b, .. }) => match child {
                Child::A => a.set_ratio_at(rest, new_ratio),
                Child::B => b.set_ratio_at(rest, new_ratio),
            },
            (_, WindowLayout::Leaf(_)) => false,
        }
    }

    /// Reset the Split node at `path` back to its default proportion — its
    /// explicit creation ratio when created with a custom ratio (e.g. a
    /// sidebar), otherwise balanced along its axis (`na / (na + nb)`, i.e.
    /// `0.5` for two panes). Returns whether it hit a Split there.
    pub(in crate::editor) fn reset_ratio_at(&mut self, path: &[Child]) -> bool {
        match (path.split_first(), self) {
            (
                None,
                WindowLayout::Split {
                    axis,
                    ratio,
                    default_ratio,
                    a,
                    b,
                },
            ) => {
                let target = default_ratio.unwrap_or_else(|| {
                    let na = a.count_along(*axis) as f32;
                    let nb = b.count_along(*axis) as f32;
                    na / (na + nb)
                });
                *ratio = target.clamp(0.1, 0.9);
                true
            }
            (Some((&child, rest)), WindowLayout::Split { a, b, .. }) => match child {
                Child::A => a.reset_ratio_at(rest),
                Child::B => b.reset_ratio_at(rest),
            },
            (_, WindowLayout::Leaf(_)) => false,
        }
    }

    /// Replace the leaf for `target` with a split of `target` (ratio
    /// `split_ratio`) and `new_id`.
    pub(in crate::editor) fn split(
        self,
        target: usize,
        axis: SplitAxis,
        new_id: usize,
        split_ratio: f32,
    ) -> WindowLayout {
        self.split_with_side(target, axis, new_id, false, split_ratio)
    }

    /// Replace the leaf for `target` with a split of `target` and `new_id`,
    /// placing `new_id` in child `a` (left/top) when `new_first` is `true`, or
    /// child `b` (right/bottom) when `false`.
    pub(in crate::editor) fn split_with_side(
        self,
        target: usize,
        axis: SplitAxis,
        new_id: usize,
        new_first: bool,
        split_ratio: f32,
    ) -> WindowLayout {
        let default_ratio = ((split_ratio - 0.5).abs() > 1e-4).then_some(split_ratio);
        match self {
            WindowLayout::Leaf(id) if id == target => {
                let (a, b) = if new_first {
                    (
                        Box::new(WindowLayout::Leaf(new_id)),
                        Box::new(WindowLayout::Leaf(id)),
                    )
                } else {
                    (
                        Box::new(WindowLayout::Leaf(id)),
                        Box::new(WindowLayout::Leaf(new_id)),
                    )
                };
                WindowLayout::Split {
                    axis,
                    ratio: split_ratio,
                    default_ratio,
                    a,
                    b,
                }
            }
            WindowLayout::Leaf(id) => WindowLayout::Leaf(id),
            WindowLayout::Split {
                axis: own,
                ratio,
                default_ratio,
                a,
                b,
            } => WindowLayout::Split {
                axis: own,
                ratio,
                default_ratio,
                a: Box::new(a.split_with_side(target, axis, new_id, new_first, split_ratio)),
                b: Box::new(b.split_with_side(target, axis, new_id, new_first, split_ratio)),
            },
        }
    }

    /// Move existing leaf `source` out of its current split and insert it as a
    /// 50/50 split on the `zone` edge of `target`. No-op if `source == target`
    /// or either leaf is missing.
    pub(in crate::editor) fn move_to_split(
        self,
        source: usize,
        target: usize,
        zone: DropZone,
    ) -> WindowLayout {
        if source == target || !self.contains(source) || !self.contains(target) {
            return self;
        }
        let Some(without_source) = self.remove(source) else {
            return WindowLayout::Leaf(source);
        };
        let (axis, new_first) = match zone {
            DropZone::Left => (SplitAxis::Horizontal, true),
            DropZone::Right => (SplitAxis::Horizontal, false),
            DropZone::Top => (SplitAxis::Vertical, true),
            DropZone::Bottom => (SplitAxis::Vertical, false),
        };
        without_source.split_with_side(target, axis, source, new_first, 0.5)
    }

    /// Remove the leaf `id`, collapsing its parent split to the sibling. `None`
    /// if `id` was the whole layout.
    pub(in crate::editor) fn remove(self, id: usize) -> Option<WindowLayout> {
        match self {
            WindowLayout::Leaf(x) if x == id => None,
            WindowLayout::Leaf(x) => Some(WindowLayout::Leaf(x)),
            WindowLayout::Split {
                axis,
                ratio,
                default_ratio,
                a,
                b,
            } => match (a.remove(id), b.remove(id)) {
                (Some(a), Some(b)) => Some(WindowLayout::Split {
                    axis,
                    ratio,
                    default_ratio,
                    a: Box::new(a),
                    b: Box::new(b),
                }),
                (Some(only), None) | (None, Some(only)) => Some(only),
                (None, None) => None,
            },
        }
    }

    /// Every leaf's rectangle within the unit square, in-order.
    pub(in crate::editor) fn rects(&self) -> Vec<(usize, URect)> {
        let mut out = Vec::new();
        self.collect_rects((0.0, 0.0, 1.0, 1.0), &mut out);
        out
    }

    fn collect_rects(&self, r: URect, out: &mut Vec<(usize, URect)>) {
        match self {
            WindowLayout::Leaf(id) => out.push((*id, r)),
            WindowLayout::Split {
                axis, ratio, a, b, ..
            } => {
                let (l, t, rt, bt) = r;
                match axis {
                    SplitAxis::Vertical => {
                        let mid = t + (bt - t) * ratio;
                        a.collect_rects((l, t, rt, mid), out);
                        b.collect_rects((l, mid, rt, bt), out);
                    }
                    SplitAxis::Horizontal => {
                        let mid = l + (rt - l) * ratio;
                        a.collect_rects((l, t, mid, bt), out);
                        b.collect_rects((mid, t, rt, bt), out);
                    }
                }
            }
        }
    }

    /// The pane adjacent to `cur` in direction `dir`: one sharing the edge and
    /// overlapping on the other axis — preferring the one level with `cur`'s
    /// top-left corner (Vim uses the cursor; the corner is a stable proxy).
    pub(in crate::editor) fn neighbor(&self, cur: usize, dir: Dir) -> Option<usize> {
        const EPS: f32 = 1e-4;
        let rects = self.rects();
        let &(_, (cl, ct, cr, cb)) = rects.iter().find(|(id, _)| *id == cur)?;
        // The reference point on the other axis: just inside the top-left
        // corner, so moving right from a tall window lands on the top-most
        // neighbor.
        let (cx, cy) = (cl + 1e-3, ct + 1e-3);
        let overlap = |a0: f32, a1: f32, b0: f32, b1: f32| (a1.min(b1) - a0.max(b0)).max(0.0);
        rects
            .iter()
            .filter(|(id, _)| *id != cur)
            .filter_map(|&(id, (l, t, r, b))| {
                let (adjacent, ov, center_hit) = match dir {
                    Dir::Left => (
                        (r - cl).abs() < EPS,
                        overlap(t, b, ct, cb),
                        t <= cy && cy <= b,
                    ),
                    Dir::Right => (
                        (l - cr).abs() < EPS,
                        overlap(t, b, ct, cb),
                        t <= cy && cy <= b,
                    ),
                    Dir::Up => (
                        (b - ct).abs() < EPS,
                        overlap(l, r, cl, cr),
                        l <= cx && cx <= r,
                    ),
                    Dir::Down => (
                        (t - cb).abs() < EPS,
                        overlap(l, r, cl, cr),
                        l <= cx && cx <= r,
                    ),
                };
                (adjacent && ov > EPS).then_some((id, center_hit, ov))
            })
            .max_by(|a, b| {
                (a.1, a.2)
                    .partial_cmp(&(b.1, b.2))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|(id, _, _)| id)
    }

    /// How many windows this subtree stacks along `axis` — a nested split of
    /// the same orientation adds its children, anything else counts once.
    fn count_along(&self, axis: SplitAxis) -> usize {
        match self {
            WindowLayout::Split {
                axis: own, a, b, ..
            } if *own == axis => a.count_along(axis) + b.count_along(axis),
            _ => 1,
        }
    }

    /// `C-w =` / `balance-windows`: make every window in a row/column the same
    /// size.
    pub(in crate::editor) fn balance(&mut self) {
        if let WindowLayout::Split {
            axis, ratio, a, b, ..
        } = self
        {
            let na = a.count_along(*axis) as f32;
            let nb = b.count_along(*axis) as f32;
            *ratio = na / (na + nb);
            a.balance();
            b.balance();
        }
    }

    /// `C-w _` / `C-w |`: give `cur` as much of `axis` as allowed.
    pub(in crate::editor) fn maximize(&mut self, cur: usize, axis: SplitAxis) {
        if let WindowLayout::Split {
            axis: own,
            ratio,
            a,
            b,
            ..
        } = self
        {
            let in_a = a.contains(cur);
            if *own == axis {
                *ratio = if in_a { 0.9 } else { 0.1 };
            }
            let child = if in_a { a } else { b };
            child.maximize(cur, axis);
        }
    }

    /// `C-w H/J/K/L`: move `cur` to be a full-height/width window at the far
    /// side of everything else.
    pub(in crate::editor) fn move_far(self, cur: usize, dir: Dir) -> WindowLayout {
        let Some(rest) = self.remove(cur) else {
            return WindowLayout::Leaf(cur);
        };
        let me = Box::new(WindowLayout::Leaf(cur));
        let rest = Box::new(rest);
        let (axis, a, b) = match dir {
            Dir::Left => (SplitAxis::Horizontal, me, rest),
            Dir::Right => (SplitAxis::Horizontal, rest, me),
            Dir::Up => (SplitAxis::Vertical, me, rest),
            Dir::Down => (SplitAxis::Vertical, rest, me),
        };
        WindowLayout::Split {
            axis,
            ratio: 0.5,
            default_ratio: None,
            a,
            b,
        }
    }

    /// Rename leaves by `map` (old id → new id) — swap / rotate window places.
    pub(in crate::editor) fn relabel(&mut self, map: &HashMap<usize, usize>) {
        match self {
            WindowLayout::Leaf(id) => {
                if let Some(&n) = map.get(id) {
                    *id = n;
                }
            }
            WindowLayout::Split { a, b, .. } => {
                a.relabel(map);
                b.relabel(map);
            }
        }
    }
}
