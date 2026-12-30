//! Window/pane (split) methods for [`Editor`], plus the split-layout tree
//! ([`WindowLayout`]) and its methods.

use gpui::ColorExt;

use super::*;

/// Whether `mode` names the dired file-tree sidebar mode (`dired-sidebar` or
/// `dired-sidebar-mode`, case-insensitive).
fn is_dired_sidebar_mode(mode: &str) -> bool {
    let trimmed = mode.trim();
    trimmed.eq_ignore_ascii_case("dired-sidebar")
        || trimmed.eq_ignore_ascii_case("dired-sidebar-mode")
}

/// Whether `doc` is the dired file-tree view buffer (`*dired-sidebar*` /
/// `dired-sidebar-mode`), which uses a minimal buffer title bar with only its
/// left icon (no title text) and a single top-right close (`x`) button.
pub(super) fn is_dired_file_tree_doc(doc: &Document) -> bool {
    if doc.special.as_deref().is_some_and(is_dired_sidebar_mode)
        || is_dired_sidebar_mode(doc.modes.major())
    {
        return true;
    }
    let display_name = doc
        .remote
        .as_deref()
        .map_or(doc.name.as_str(), |r| r.remote_name.as_str());
    let bare = display_name
        .split_once(':')
        .map_or(display_name, |(_, rest)| rest);
    let bare = bare
        .rsplit_once('<')
        .filter(|(_, suffix)| suffix.ends_with('>') && suffix.len() > 1)
        .map_or(bare, |(prefix, _)| prefix);
    bare.eq_ignore_ascii_case("*dired-sidebar*")
}

/// Delay before showing a hover tooltip on a buffer-title icon button.
const PANE_ICON_TOOLTIP_DELAY: Duration = Duration::from_millis(350);

/// Theme-aware tooltip pill shown when hovering a buffer-title icon.
struct IconTooltip {
    text: SharedString,
}

impl gpui::Render for IconTooltip {
    fn render(
        &mut self,
        _window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) -> impl gpui::IntoElement {
        let theme = cx.global::<Theme>();
        let fg = theme.foreground();
        let bg = theme.color("mode-line-bg", theme.title_bar_pill_bg());
        let dim = theme.color("dim", fg);
        let mut hairline = dim;
        hairline.alpha *= 0.4;
        let glass = cx.global::<crate::settings::Settings>().liquid_glass();
        let dark = crate::glass::is_dark(bg);

        let pill_body = div()
            .px(px(8.))
            .py(px(4.))
            .whitespace_nowrap()
            .text_size(px(11.5))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(fg)
            .child(self.text.clone());

        let pill = if glass {
            crate::glass::floating_glass_panel(pill_body, bg, px(6.), dark)
        } else {
            pill_body
                .bg(bg)
                .border_1()
                .border_color(hairline)
                .rounded(px(6.))
                .shadow_sm()
        };

        // Offset slightly below the cursor so the pointer does not obscure the label.
        div().pt(px(16.)).px(px(4.)).child(pill)
    }
}

fn pane_icon_tooltip(
    label: &'static str,
) -> impl Fn(&mut gpui::Window, &mut gpui::App) -> gpui::AnyView + 'static {
    pane_text_tooltip(SharedString::from(label))
}

fn pane_text_tooltip(
    label: SharedString,
) -> impl Fn(&mut gpui::Window, &mut gpui::App) -> gpui::AnyView + 'static {
    move |_window, cx| {
        cx.new(|_| IconTooltip {
            text: label.clone(),
        })
        .into()
    }
}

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
    pub(super) fn from_vertical(vertical: bool) -> Self {
        if vertical {
            Self::Vertical
        } else {
            Self::Horizontal
        }
    }

    /// Whether this is the stacked axis (the [`LayoutSpec`] `vertical` flag).
    pub(super) fn is_vertical(self) -> bool {
        self == Self::Vertical
    }
}

/// Which child of a [`WindowLayout::Split`] a path step descends into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Child {
    A,
    B,
}

/// The split layout: a binary tree whose leaves are pane ids. `ratio` is the
/// fraction of the split's extent given to child `a` (the other gets `1 - ratio`);
/// resize commands nudge it.
pub(super) enum WindowLayout {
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
pub(super) fn drop_zone_for_point(bounds: Bounds<Pixels>, pos: Point<Pixels>) -> DropZone {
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
pub(super) fn union_bounds(rects: &[Bounds<Pixels>]) -> Option<Bounds<Pixels>> {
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
pub(super) enum Dir {
    Left,
    Down,
    Up,
    Right,
}

/// A pane's rectangle in layout units: `(left, top, right, bottom)` within the
/// unit square — computed from the split tree alone, so it never depends on
/// what was last painted.
pub(super) type URect = (f32, f32, f32, f32);

impl WindowLayout {
    /// Whether this subtree contains pane `id`.
    pub(super) fn contains(&self, id: usize) -> bool {
        match self {
            WindowLayout::Leaf(x) => *x == id,
            WindowLayout::Split { a, b, .. } => a.contains(id) || b.contains(id),
        }
    }

    /// In-order list of pane ids (left-to-right / top-to-bottom) — the
    /// `other-window` cycle order.
    pub(super) fn leaves(&self) -> Vec<usize> {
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
    pub(super) fn resize(&mut self, pane: usize, axis: SplitAxis, delta: f32) -> bool {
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
    pub(super) fn node_at(&self, path: &[Child]) -> Option<&WindowLayout> {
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
    pub(super) fn set_ratio_at(&mut self, path: &[Child], new_ratio: f32) -> bool {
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
    pub(super) fn reset_ratio_at(&mut self, path: &[Child]) -> bool {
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
    pub(super) fn split(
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
    pub(super) fn split_with_side(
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
    pub(super) fn move_to_split(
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
    pub(super) fn remove(self, id: usize) -> Option<WindowLayout> {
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
    pub(super) fn rects(&self) -> Vec<(usize, URect)> {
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
    pub(super) fn neighbor(&self, cur: usize, dir: Dir) -> Option<usize> {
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
    pub(super) fn balance(&mut self) {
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
    pub(super) fn maximize(&mut self, cur: usize, axis: SplitAxis) {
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
    pub(super) fn move_far(self, cur: usize, dir: Dir) -> WindowLayout {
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
    pub(super) fn relabel(&mut self, map: &HashMap<usize, usize>) {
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

impl Editor {
    pub(super) fn pane(&self, id: usize) -> Option<&Pane> {
        self.panes.iter().find(|p| p.id == id)
    }

    /// Mark a newly-split pane's cloned initial buffer as a transient seed so
    /// replacing it with the command's target buffer does not push the seed
    /// onto the pane's history.
    pub(super) fn mark_pane_ephemeral(&mut self, id: usize) {
        if let Some(pane) = self.panes.iter_mut().find(|p| p.id == id) {
            pane.ephemeral_initial = true;
        }
    }

    /// Clear `ephemeral_initial` on pane `id` after a synchronous switch that
    /// may have been a no-op because the pane already showed the target buffer.
    pub(super) fn clear_pane_ephemeral(&mut self, id: usize) {
        if let Some(pane) = self.panes.iter_mut().find(|p| p.id == id) {
            pane.ephemeral_initial = false;
        }
    }

    /// Whether `name` is an interactive command that creates a new terminal.
    pub(super) fn is_new_term_command(name: &str) -> bool {
        matches!(name.trim(), "term" | "ansi-term" | "multiplexer-term")
    }

    /// Whether the selected pane currently holds a disposable empty placeholder
    /// buffer (such as the blank `[No Name]` created by a fresh workspace tab,
    /// or the `*welcome*` splash when it is the sole window) that should be
    /// reused in place rather than kept beside a new right-hand split.
    fn is_reusable_empty_pane(&self) -> bool {
        let doc = &self.active;
        if self.panes.len() == 1 && doc.name == "*welcome*" {
            return true;
        }
        doc.path.is_none()
            && doc.special.is_none()
            && doc.remote.is_none()
            && !doc.modified
            && doc.buffer.len() == 0
            && (doc.name == "[No Name]" || doc.name.starts_with("[No Name]<"))
    }

    /// Split the selected pane horizontally (new panel to the right), mark its
    /// cloned buffer ephemeral so it doesn't pollute history, and focus the new
    /// right-hand pane — unless the current pane is a reusable empty placeholder.
    pub(super) fn split_right_for_minibuffer_open(&mut self, cx: &mut Context<Self>) {
        if self.is_reusable_empty_pane() {
            return;
        }
        let new_id = self.next_pane_id;
        self.split_window(SplitAxis::Horizontal, cx);
        self.mark_pane_ephemeral(new_id);
        self.select_pane(new_id, cx);
    }

    /// Prepare the target pane before opening or creating a file from the
    /// minibuffer or Helm:
    /// - If a pane in the current workspace already displays that file, focus
    ///   that pane rather than duplicating it.
    /// - If `input` resolves to a directory, leave panes unchanged.
    /// - Otherwise split to the right (reusing an empty placeholder pane if
    ///   active) so the file opens in a new panel on the right by default.
    pub(super) fn prepare_right_split_for_file(&mut self, input: &str, cx: &mut Context<Self>) {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return;
        }
        let path = std::path::PathBuf::from(expand_path(trimmed));
        if path.as_os_str().is_empty() {
            return;
        }
        let path = crate::remote::canonical(&path).unwrap_or(path);
        if path.is_dir() {
            return;
        }
        let identity = super::buffers::file_identity(&path);
        let existing_doc = self.docs().find(|d| {
            d.path
                .as_deref()
                .is_some_and(|p| super::buffers::file_identity(p) == identity)
        });
        if let Some(doc) = existing_doc {
            if let Some(pane_id) = self
                .panes
                .iter()
                .find(|p| p.buffer == doc.name)
                .map(|p| p.id)
            {
                self.select_pane(pane_id, cx);
                return;
            }
            // Already open in another tab group: don't split the current group —
            // let `find_file` -> `switch_to_visiting` shift to that tab group.
            if self.find_buffer_in_other_tab_group(&doc.name).is_some() {
                return;
            }
        }
        self.split_right_for_minibuffer_open(cx);
    }

    /// Update every pane's current buffer and history after a buffer rename
    /// (across both the active workspace and all inactive workspace tabs).
    pub(super) fn rename_pane_buffers(&mut self, old: &str, new: &str) {
        for pane in &mut self.panes {
            pane.rename_buffer(old, new);
        }
        for (idx, ws) in self.workspace_tabs.iter_mut().enumerate() {
            if idx != self.active_workspace_idx {
                for pane in &mut ws.panes {
                    pane.rename_buffer(old, new);
                }
            }
        }
    }

    /// Remove a killed buffer from every pane's recent-buffer history (and
    /// repair any inactive workspace pane that was displaying the killed buffer).
    pub(super) fn forget_pane_history(&mut self, name: &str) {
        for pane in &mut self.panes {
            pane.forget_history(name);
        }
        let local_fallback = if self.active.name != name && self.active.remote.is_none() {
            self.active.name.clone()
        } else {
            self.inactive
                .iter()
                .rev()
                .find(|d| d.name != name && d.remote.is_none())
                .map(|d| d.name.clone())
                .unwrap_or_else(|| "*scratch*".to_string())
        };
        for idx in 0..self.workspace_tabs.len() {
            if idx == self.active_workspace_idx {
                continue;
            }
            for pane in &mut self.workspace_tabs[idx].panes {
                pane.forget_history(name);
            }
            let ws_host = self.workspace_tabs[idx]
                .host
                .remote_alias()
                .map(str::to_string);
            let mut repairs: Vec<(usize, String)> = Vec::new();
            for pane in &self.workspace_tabs[idx].panes {
                if pane.buffer == name {
                    let replacement = pane
                        .history
                        .iter()
                        .rev()
                        .find(|h| {
                            h.as_str() != name
                                && self.doc_by_name(h).is_some_and(|d| {
                                    d.remote.as_deref().map(|r| r.host_alias.as_str())
                                        == ws_host.as_deref()
                                })
                        })
                        .cloned()
                        .or_else(|| {
                            if ws_host.is_none() {
                                Some(local_fallback.clone())
                            } else {
                                self.docs()
                                    .find(|d| {
                                        d.name != name
                                            && d.remote.as_deref().map(|r| r.host_alias.as_str())
                                                == ws_host.as_deref()
                                    })
                                    .map(|d| d.name.clone())
                            }
                        });
                    if let Some(replacement) = replacement {
                        repairs.push((pane.id, replacement));
                    }
                }
            }
            for (pane_id, replacement) in repairs {
                if let Some(pane) = self.workspace_tabs[idx]
                    .panes
                    .iter_mut()
                    .find(|p| p.id == pane_id)
                {
                    pane.buffer = replacement;
                    pane.point = 0;
                    pane.scroll = px(0.);
                }
            }
        }
    }

    /// ID of the currently active workspace tab group, if any.
    pub(super) fn active_tab_group_id(&self) -> Option<u64> {
        self.workspace_tabs
            .get(self.active_workspace_idx)
            .map(|w| w.id)
    }

    /// Host domain of the currently active workspace tab.
    pub(super) fn active_workspace_host(&self) -> &WorkspaceHost {
        self.workspace_tabs
            .get(self.active_workspace_idx)
            .map_or(&WorkspaceHost::Local, |w| &w.host)
    }

    /// `(host_alias, remote_group_id)` if the currently active workspace tab
    /// mirrors a remote multiplexer host's structured tab group.
    pub(super) fn active_remote_tab_group(&self) -> Option<(&str, u64)> {
        self.active_workspace_host().remote_tab_group()
    }

    /// Preferred local ([`WorkspaceHost::Local`]) workspace tab id to restore
    /// when switching back from a remote multiplexer host.
    pub(super) fn preferred_local_workspace_id(&self) -> Option<u64> {
        if let Some(id) = self.last_local_workspace_id
            && self
                .workspace_tabs
                .iter()
                .any(|w| w.id == id && w.host.is_local())
        {
            return Some(id);
        }
        self.workspace_tabs
            .iter()
            .find(|w| w.host.is_local())
            .map(|w| w.id)
    }

    /// Workspace tab IDs belonging to the same host domain (local vs a given
    /// remote host alias) as the currently active workspace tab.
    pub(super) fn same_host_workspace_tab_ids(&self) -> Vec<u64> {
        let cur_host = self.active_workspace_host().remote_alias();
        self.workspace_tabs
            .iter()
            .filter(|w| w.host.remote_alias() == cur_host)
            .map(|w| w.id)
            .collect()
    }

    /// Count of local ([`WorkspaceHost::Local`]) workspace tabs.
    pub(super) fn local_workspace_tab_count(&self) -> usize {
        self.workspace_tabs
            .iter()
            .filter(|w| w.host.is_local())
            .count()
    }

    /// True when the editor has exactly one local workspace tab and that tab
    /// currently displays a single pane (the mode where [`Self::titlebar_tabs`]
    /// renders every open Primary local buffer as its own tab).
    pub(super) fn is_single_pane_single_local_ws(&self) -> bool {
        let mut local_idx: Option<usize> = None;
        for (idx, ws) in self.workspace_tabs.iter().enumerate() {
            if ws.host.is_local() {
                if local_idx.is_some() {
                    return false;
                }
                local_idx = Some(idx);
            }
        }
        let Some(idx) = local_idx else {
            return false;
        };
        let pane_count = if idx == self.active_workspace_idx {
            self.panes.len()
        } else {
            self.workspace_tabs[idx].panes.len()
        };
        pane_count == 1
    }

    /// When leaving single-workspace, single-pane mode (e.g. creating a second
    /// tab group or splitting from a multiplexer client), promote any unattached
    /// `Primary` local buffers that were visible as tabs into their own
    /// single-pane local [`WorkspaceTab`]s in stable document-ID order so no
    /// existing tab disappears from the title bar.
    pub(super) fn promote_single_workspace_primary_buffers_to_tab_groups(
        &mut self,
        exclude_buf_id: Option<crate::multiplexer::BufferId>,
    ) {
        if !self.is_single_pane_single_local_ws() {
            return;
        }
        let Some(mut local_ws_idx) = self.workspace_tabs.iter().position(|w| w.host.is_local())
        else {
            return;
        };
        let sole_buf_name = if local_ws_idx == self.active_workspace_idx {
            self.panes.first().map(|p| p.buffer.clone())
        } else {
            self.workspace_tabs[local_ws_idx]
                .panes
                .first()
                .map(|p| p.buffer.clone())
        };
        let sole_doc_id = sole_buf_name.as_deref().and_then(|name| {
            self.doc_by_name(name)
                .filter(|d| {
                    d.remote.is_none()
                        && titlebar_menu::doc_tab_tier(d) == titlebar_menu::BufferTabTier::Primary
                })
                .map(|d| d.id)
        });

        let mut unattached: Vec<(crate::multiplexer::BufferId, String, usize, Pixels)> = self
            .docs()
            .filter(|d| {
                d.remote.is_none()
                    && titlebar_menu::doc_tab_tier(d) == titlebar_menu::BufferTabTier::Primary
                    && sole_buf_name.as_deref() != Some(d.name.as_str())
                    && exclude_buf_id != Some(d.id)
            })
            .map(|d| (d.id, d.name.clone(), d.selected_range.end, d.scroll_offset))
            .collect();
        if unattached.is_empty() {
            return;
        }
        unattached.sort_by_key(|(id, _, _, _)| *id);

        let mut before = Vec::new();
        let mut after = Vec::new();
        for item in unattached {
            if sole_doc_id.is_none_or(|sid| item.0 < sid) {
                before.push(item);
            } else {
                after.push(item);
            }
        }

        for (_, name, point, scroll) in before {
            let ws_id = self.next_workspace_id;
            self.next_workspace_id += 1;
            self.workspace_tabs.insert(
                local_ws_idx,
                WorkspaceTab {
                    id: ws_id,
                    host: WorkspaceHost::Local,
                    panes: vec![Pane::new(0, name, point, scroll)],
                    layout: WindowLayout::Leaf(0),
                    selected_pane: 0,
                    zoomed_pane: None,
                    last_pane: None,
                    next_pane_id: 1,
                    winner: winner::Winner::default(),
                    show_non_primary: false,
                },
            );
            if local_ws_idx <= self.active_workspace_idx {
                self.active_workspace_idx += 1;
            }
            local_ws_idx += 1;
        }

        for (insert_after, (_, name, point, scroll)) in (local_ws_idx + 1..).zip(after) {
            let ws_id = self.next_workspace_id;
            self.next_workspace_id += 1;
            self.workspace_tabs.insert(
                insert_after,
                WorkspaceTab {
                    id: ws_id,
                    host: WorkspaceHost::Local,
                    panes: vec![Pane::new(0, name, point, scroll)],
                    layout: WindowLayout::Leaf(0),
                    selected_pane: 0,
                    zoomed_pane: None,
                    last_pane: None,
                    next_pane_id: 1,
                    winner: winner::Winner::default(),
                    show_non_primary: false,
                },
            );
            if insert_after <= self.active_workspace_idx {
                self.active_workspace_idx += 1;
            }
        }
    }

    /// Attach a local buffer into its own background local [`WorkspaceTab`] if
    /// it is not already displayed in any local workspace tab, without stealing
    /// the host user's active tab group.
    pub(super) fn attach_inactive_buffer_to_new_local_tab_group(
        &mut self,
        buf_name: String,
        show_non_primary: bool,
    ) -> Option<u64> {
        let already_shown = self.workspace_tabs.iter().enumerate().any(|(idx, ws)| {
            if ws.host.is_remote() {
                return false;
            }
            let panes = if idx == self.active_workspace_idx {
                self.panes.as_slice()
            } else {
                ws.panes.as_slice()
            };
            panes.iter().any(|p| p.buffer == buf_name)
        });
        if already_shown {
            return None;
        }
        let (point, scroll) = self
            .doc_by_name(&buf_name)
            .map(|d| (d.selected_range.end, d.scroll_offset))
            .unwrap_or((0, px(0.)));
        let ws_id = self.next_workspace_id;
        self.next_workspace_id += 1;
        self.workspace_tabs.push(WorkspaceTab {
            id: ws_id,
            host: WorkspaceHost::Local,
            panes: vec![Pane::new(0, buf_name, point, scroll)],
            layout: WindowLayout::Leaf(0),
            selected_pane: 0,
            zoomed_pane: None,
            last_pane: None,
            next_pane_id: 1,
            winner: winner::Winner::default(),
            show_non_primary,
        });
        Some(ws_id)
    }

    /// Return from any remote workspace tab to the preferred local workspace
    /// tab (creating a fresh local workspace tab if none exists).
    pub(super) fn ensure_local_workspace(&mut self, cx: &mut Context<Self>) {
        if self.active_workspace_host().is_local() {
            return;
        }
        if let Some(local_ws_id) = self.preferred_local_workspace_id() {
            self.switch_workspace_tab(local_ws_id, cx);
            return;
        }
        let local_seed = self
            .inactive
            .iter()
            .rev()
            .find(|d| d.remote.is_none())
            .map(|d| d.name.clone())
            .unwrap_or_else(|| "*scratch*".to_string());
        let id = self.next_workspace_id;
        self.next_workspace_id += 1;
        self.workspace_tabs.push(WorkspaceTab {
            id,
            host: WorkspaceHost::Local,
            panes: vec![Pane::new(0, local_seed, 0, px(0.))],
            layout: WindowLayout::Leaf(0),
            selected_pane: 0,
            zoomed_pane: None,
            last_pane: None,
            next_pane_id: 1,
            winner: winner::Winner::default(),
            show_non_primary: false,
        });
        let target_idx = self.workspace_tabs.len() - 1;
        self.swap_workspace_tab_state(target_idx);
        self.sync_active_buffer_to_selected_pane(cx);
        // Deliberately switching workspace tabs should let `buffer-select-hook`
        // (e.g. `perspective-follow`) track the target tab group's project
        // without altering the tab group's `show_non_primary` visibility flag.
        self.run_hook("buffer-select-hook");
        self.sync_tab_groups();
        cx.notify();
    }

    /// Switch into (or create) the dedicated ad-hoc remote workspace tab
    /// ([`WorkspaceHost::RemoteHost`]) for `alias` and display `target_buf` in
    /// it, preserving all local workspace tabs and any mirrored structured
    /// remote tab groups intact.
    pub(super) fn switch_to_remote_host_workspace(
        &mut self,
        alias: &str,
        target_buf: &str,
        cx: &mut Context<Self>,
    ) {
        let existing_idx = self
            .workspace_tabs
            .iter()
            .position(|w| matches!(&w.host, WorkspaceHost::RemoteHost(a) if a == alias));
        if let Some(idx) = existing_idx {
            if idx != self.active_workspace_idx {
                self.swap_workspace_tab_state(idx);
            }
            if let Some(pane_id) = self.pane_showing_buffer(target_buf) {
                if pane_id != self.selected_pane {
                    self.save_selected_pane();
                    self.last_pane = Some(self.selected_pane);
                    self.selected_pane = pane_id;
                    if self.zoomed_pane.is_some_and(|z| z != pane_id) {
                        self.clear_zoom();
                    }
                }
                self.sync_active_buffer_to_selected_pane_ex(true, cx);
            } else {
                // Ensure the selected pane points to a valid buffer for `alias`
                // before switching to `target_buf`.
                self.switch_to_buffer_in_current_pane(target_buf, true, cx);
            }
            self.sync_tab_groups();
            cx.notify();
            return;
        }
        let ws_id = self.next_workspace_id;
        self.next_workspace_id += 1;
        self.workspace_tabs.push(WorkspaceTab {
            id: ws_id,
            host: WorkspaceHost::RemoteHost(alias.to_string()),
            panes: vec![Pane::new(0, target_buf.to_string(), 0, px(0.))],
            layout: WindowLayout::Leaf(0),
            selected_pane: 0,
            zoomed_pane: None,
            last_pane: None,
            next_pane_id: 1,
            winner: winner::Winner::default(),
            show_non_primary: false,
        });
        let target_idx = self.workspace_tabs.len() - 1;
        self.swap_workspace_tab_state(target_idx);
        self.sync_active_buffer_to_selected_pane_ex(true, cx);
        self.sync_tab_groups();
        cx.notify();
    }

    /// Run `f` inside `target_tab_group_id` without switching the user's active
    /// tab group or stealing terminal focus when targeting a background tab
    /// group. When `target_tab_group_id` is `None` or already active, runs `f`
    /// directly in place.
    pub(super) fn with_target_tab_group<T>(
        &mut self,
        target_tab_group_id: Option<u64>,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Self, &mut Context<Self>) -> Result<T, String>,
    ) -> Result<T, String> {
        let Some(target_id) = target_tab_group_id else {
            return f(self, cx);
        };
        let Some(target_idx) = self.workspace_tabs.iter().position(|w| w.id == target_id) else {
            return Err(format!("no tab group #{target_id}"));
        };
        if target_idx == self.active_workspace_idx {
            return f(self, cx);
        }

        let orig_id = self.workspace_tabs[self.active_workspace_idx].id;
        let orig_selected_range = self.active.selected_range.clone();
        let orig_selection_reversed = self.active.selection_reversed;
        let orig_scroll = self.active.scroll_offset;
        let saved_window_active = std::mem::replace(&mut self.blink.window_active, false);
        let saved_last_focused_terminal = self.last_focused_terminal.take();
        let saved_suppress = std::mem::replace(&mut self.suppress_tab_group_shift, true);
        let saved_pane_bounds = std::mem::take(&mut self.pane_bounds);
        let saved_pane_drag = self.pane_drag.take();
        let saved_hovered_pane_title = self.hovered_pane_title.take();
        let saved_hovered_pane_header = self.hovered_pane_header.take();
        let saved_extra_cursors = std::mem::take(&mut self.extra_cursors);
        let saved_snippet_fields = std::mem::take(&mut self.snippet_fields);
        let saved_avy_hints = std::mem::take(&mut self.avy_hints);
        let saved_last_yank = self.last_yank.take();
        let saved_last_was_yank = self.last_was_yank;
        let saved_sub_confirm = self.vim.sub_confirm.take();
        let saved_completion_popup = self.completion_popup.take();
        let saved_completion_popup_hit = self.completion_popup_hit.take();
        let saved_completion_range = self.completion_range.take();
        let saved_completion_auto_pending = self.completion_auto_pending;
        let saved_render_redirect = self.render_redirect.take();

        self.swap_workspace_tab_state(target_idx);
        self.sync_active_buffer_to_selected_pane_ex(false, cx);

        let result = f(self, cx);

        if let Some(orig_idx) = self.workspace_tabs.iter().position(|w| w.id == orig_id) {
            self.swap_workspace_tab_state(orig_idx);
            self.sync_active_buffer_to_selected_pane_ex(false, cx);
            let start =
                crate::script::snap_byte(self.active.buffer.rope(), orig_selected_range.start);
            let end = crate::script::snap_byte(self.active.buffer.rope(), orig_selected_range.end)
                .max(start);
            self.active.selected_range = start..end;
            self.active.selection_reversed = orig_selection_reversed;
            self.active.scroll_offset = orig_scroll;
        }

        self.pane_bounds = saved_pane_bounds;
        self.pane_drag = saved_pane_drag;
        self.hovered_pane_title = saved_hovered_pane_title;
        self.hovered_pane_header = saved_hovered_pane_header;
        self.extra_cursors = saved_extra_cursors;
        self.snippet_fields = saved_snippet_fields;
        self.avy_hints = saved_avy_hints;
        self.last_yank = saved_last_yank;
        self.last_was_yank = saved_last_was_yank;
        self.vim.sub_confirm = saved_sub_confirm;
        self.completion_popup = saved_completion_popup;
        self.completion_popup_hit = saved_completion_popup_hit;
        self.completion_range = saved_completion_range;
        self.completion_auto_pending = saved_completion_auto_pending;
        self.render_redirect = saved_render_redirect;
        self.suppress_tab_group_shift = saved_suppress;
        self.blink.window_active = saved_window_active;
        self.last_focused_terminal = saved_last_focused_terminal;
        self.sync_buffers();
        self.sync_tab_groups();
        cx.notify();
        result
    }

    /// Run `f` with `pane_id` selected inside `tab_group_id` (without switching
    /// the active tab group if `tab_group_id` is currently inactive). Used by
    /// async file-open callbacks initiated for a specific tab group/pane.
    pub(super) fn with_target_tab_group_and_pane(
        &mut self,
        tab_group_id: u64,
        pane_id: usize,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Self, &mut Context<Self>),
    ) {
        let _ = self.with_target_tab_group(Some(tab_group_id), cx, |editor, cx| {
            if editor.layout.contains(pane_id) && editor.pane(pane_id).is_some() {
                editor.select_pane(pane_id, cx);
            }
            f(editor, cx);
            Ok(())
        });
    }

    /// Snapshot live pane/layout state into the active workspace tab slot and
    /// load `target_idx`'s layout as the live view.
    pub(super) fn swap_workspace_tab_state(&mut self, target_idx: usize) {
        if target_idx == self.active_workspace_idx || target_idx >= self.workspace_tabs.len() {
            return;
        }
        self.save_selected_pane();
        let cur = self.active_workspace_idx;
        if self.workspace_tabs[cur].host.is_local() {
            self.last_local_workspace_id = Some(self.workspace_tabs[cur].id);
        }
        let saved_panes = std::mem::take(&mut self.panes);
        let saved_layout = std::mem::replace(&mut self.layout, WindowLayout::Leaf(0));
        let saved_selected = self.selected_pane;
        let saved_zoomed = self.zoomed_pane;
        let saved_last = self.last_pane;
        let saved_next = self.next_pane_id;
        let saved_winner = std::mem::take(&mut self.winner);
        self.workspace_tabs[cur].panes = saved_panes;
        self.workspace_tabs[cur].layout = saved_layout;
        self.workspace_tabs[cur].selected_pane = saved_selected;
        self.workspace_tabs[cur].zoomed_pane = saved_zoomed;
        self.workspace_tabs[cur].last_pane = saved_last;
        self.workspace_tabs[cur].next_pane_id = saved_next;
        self.workspace_tabs[cur].winner = saved_winner;

        self.panes = std::mem::take(&mut self.workspace_tabs[target_idx].panes);
        self.layout = std::mem::replace(
            &mut self.workspace_tabs[target_idx].layout,
            WindowLayout::Leaf(0),
        );
        self.selected_pane = self.workspace_tabs[target_idx].selected_pane;
        self.zoomed_pane = self.workspace_tabs[target_idx].zoomed_pane;
        self.last_pane = self.workspace_tabs[target_idx].last_pane;
        self.next_pane_id = self.workspace_tabs[target_idx].next_pane_id;
        self.winner = std::mem::take(&mut self.workspace_tabs[target_idx].winner);
        self.active_workspace_idx = target_idx;
        if self.workspace_tabs[target_idx].host.is_local() {
            self.last_local_workspace_id = Some(self.workspace_tabs[target_idx].id);
        }
        self.pane_bounds.clear();
        self.pane_card_bounds.borrow_mut().clear();
        self.pane_drag = None;
        self.hovered_pane_title = None;
        self.hovered_pane_header = None;
    }

    /// Find the first pane displaying `name` in the currently active tab group,
    /// preferring the selected pane if it already shows `name`.
    pub(super) fn pane_showing_buffer(&self, name: &str) -> Option<usize> {
        if self
            .pane(self.selected_pane)
            .is_some_and(|p| p.buffer == name)
        {
            return Some(self.selected_pane);
        }
        self.panes.iter().find(|p| p.buffer == name).map(|p| p.id)
    }

    /// If `name` is NOT displayed in the currently focused tab group (of its
    /// own host domain), search other workspace tab groups belonging to the
    /// same host domain for a pane displaying `name`, returning
    /// `(workspace_idx, pane_id)` (preferring structured remote tab groups over
    /// ad-hoc remote host tabs, and preferring that tab group's selected pane).
    pub(super) fn find_buffer_in_other_tab_group(&self, name: &str) -> Option<(usize, usize)> {
        let target_host = self
            .doc_by_name(name)
            .and_then(|d| d.remote.as_deref())
            .map(|r| r.host_alias.as_str());
        if self.workspace_tabs.len() <= 1
            || (self.active_workspace_host().remote_alias() == target_host
                && self.panes.iter().any(|p| p.buffer == name))
        {
            return None;
        }
        let mut fallback_remote_host: Option<(usize, usize)> = None;
        for (ws_idx, ws) in self.workspace_tabs.iter().enumerate() {
            if ws_idx == self.active_workspace_idx || ws.host.remote_alias() != target_host {
                continue;
            }
            let hit = if ws
                .panes
                .iter()
                .any(|p| p.id == ws.selected_pane && p.buffer == name)
            {
                Some((ws_idx, ws.selected_pane))
            } else {
                ws.panes
                    .iter()
                    .find(|p| p.buffer == name)
                    .map(|pane| (ws_idx, pane.id))
            };
            if let Some(hit) = hit {
                if matches!(ws.host, WorkspaceHost::RemoteHost(_)) {
                    if fallback_remote_host.is_none() {
                        fallback_remote_host = Some(hit);
                    }
                } else {
                    return Some(hit);
                }
            }
        }
        fallback_remote_host
    }

    /// Whether `name` is displayed in any pane other than `exclude_pane_id` in
    /// the active tab group, or in any pane of another workspace tab group.
    pub(super) fn buffer_in_any_other_pane(
        &self,
        exclude_pane_id: Option<usize>,
        name: &str,
    ) -> bool {
        if self
            .panes
            .iter()
            .any(|p| Some(p.id) != exclude_pane_id && p.buffer == name)
        {
            return true;
        }
        self.workspace_tabs.iter().enumerate().any(|(idx, ws)| {
            idx != self.active_workspace_idx && ws.panes.iter().any(|p| p.buffer == name)
        })
    }

    /// If `name` is currently displayed in another workspace tab group (and not
    /// in the focused tab group), shift to that tab group and focus the pane
    /// showing `name`. Returns `true` when a tab-group shift occurred.
    pub(super) fn switch_to_other_tab_group_for_buffer(
        &mut self,
        name: &str,
        deliberate: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((ws_idx, pane_id)) = self.find_buffer_in_other_tab_group(name) else {
            return false;
        };
        self.swap_workspace_tab_state(ws_idx);
        self.selected_pane = pane_id;
        if self.zoomed_pane.is_some_and(|z| z != pane_id) {
            self.clear_zoom();
        }
        self.sync_active_buffer_to_selected_pane_ex(deliberate, cx);
        self.sync_tab_groups();
        cx.notify();
        true
    }

    /// Switch to workspace tab group `tab_group_id` (if different from the
    /// currently focused group) and focus/activate buffer `name` within it.
    pub(crate) fn switch_to_buffer_in_tab_group(
        &mut self,
        tab_group_id: u64,
        name: &str,
        cx: &mut Context<Self>,
    ) {
        let name = name.trim();
        if !self.has_buffer(name) {
            self.echo(format!("No buffer named {name}"), cx);
            return;
        }
        let Some(target_idx) = self
            .workspace_tabs
            .iter()
            .position(|w| w.id == tab_group_id)
        else {
            self.switch_to_buffer(name, cx);
            return;
        };
        if target_idx != self.active_workspace_idx {
            self.swap_workspace_tab_state(target_idx);
            if let Some(pane_id) = self.pane_showing_buffer(name) {
                self.selected_pane = pane_id;
                if self.zoomed_pane.is_some_and(|z| z != pane_id) {
                    self.clear_zoom();
                }
                self.sync_active_buffer_to_selected_pane_ex(true, cx);
                self.sync_tab_groups();
                cx.notify();
                return;
            }
            self.sync_active_buffer_to_selected_pane_ex(false, cx);
            self.switch_to_buffer_in_current_pane(name, true, cx);
            return;
        }
        // Target tab group is already focused: if `name` is visible in another
        // pane of this tab group, focus that pane instead of duplicating it.
        if let Some(pane_id) = self.pane_showing_buffer(name) {
            if pane_id != self.selected_pane {
                self.save_selected_pane();
                self.last_pane = Some(self.selected_pane);
                self.selected_pane = pane_id;
                if self.zoomed_pane.is_some_and(|z| z != pane_id) {
                    self.clear_zoom();
                }
                self.sync_active_buffer_to_selected_pane_ex(true, cx);
                self.sync_tab_groups();
            }
            cx.notify();
            return;
        }
        self.switch_to_buffer_in_current_pane(name, true, cx);
    }

    /// Focus `name` in response to clicking an OS completion notification,
    /// returning `true` if this editor owns that buffer.
    pub fn focus_notification_buffer(&mut self, name: &str, cx: &mut Context<Self>) -> bool {
        if !self.has_buffer(name) {
            return false;
        }
        if name != self.active.name {
            if let Some(pane_id) = self.pane_showing_buffer(name) {
                if pane_id != self.selected_pane {
                    self.save_selected_pane();
                    self.last_pane = Some(self.selected_pane);
                    self.selected_pane = pane_id;
                    if self.zoomed_pane.is_some_and(|z| z != pane_id) {
                        self.clear_zoom();
                    }
                    self.sync_active_buffer_to_selected_pane_ex(true, cx);
                    self.sync_tab_groups();
                }
            } else {
                self.switch_to_buffer(name, cx);
            }
        }
        self.active.has_unread_completion = false;
        self.active.banner_sent_since_focus = false;
        crate::notify::dismiss_completion_banner(cx, name);
        cx.notify();
        true
    }

    /// Restore `self.active` to match the currently selected pane's buffer,
    /// point, and scroll after switching workspace tabs.
    pub(super) fn sync_active_buffer_to_selected_pane(&mut self, cx: &mut Context<Self>) {
        self.sync_active_buffer_to_selected_pane_ex(false, cx);
    }

    fn sync_active_buffer_to_selected_pane_ex(&mut self, deliberate: bool, cx: &mut Context<Self>) {
        let target_buffer = self
            .pane(self.selected_pane)
            .map(|p| p.buffer.clone())
            .unwrap_or_default();
        let restore = self.pane(self.selected_pane).map(|p| (p.point, p.scroll));
        if !target_buffer.is_empty() && target_buffer != self.active.name {
            if self.has_buffer(&target_buffer) {
                self.switch_to_buffer_in_current_pane(&target_buffer, deliberate, cx);
            } else {
                let fallback = self.active.name.clone();
                let selected = self.selected_pane;
                if let Some(pane) = self.panes.iter_mut().find(|p| p.id == selected) {
                    pane.buffer = fallback;
                }
            }
        }
        if let Some((point, scroll)) = restore {
            let point = crate::script::snap_byte(self.active.buffer.rope(), point);
            self.move_to(point, cx);
            self.active.scroll_offset = scroll;
        }
    }

    /// Prepare a fresh workspace tab (or reuse the active workspace tab in
    /// place when it holds only non-primary special buffers) with pane 0 marked
    /// ephemeral and ready to receive a new buffer.
    fn prepare_new_workspace_tab(&mut self) {
        self.context_menu = None;
        self.buffer_switcher_fold_menu();
        let active_is_remote = self.active_workspace_host().is_remote();
        let active_show_non_primary =
            self.workspace_tabs[self.active_workspace_idx].show_non_primary;
        let active_ws_has_visible_tab = self.panes.iter().any(|p| {
            let doc = self.doc_by_name(&p.buffer).unwrap_or(&self.active);
            let tier = titlebar_menu::doc_tab_tier(doc);
            tier == titlebar_menu::BufferTabTier::Primary
                || (active_show_non_primary && tier != titlebar_menu::BufferTabTier::Placeholder)
        });
        let seed_buffer = if active_is_remote {
            self.inactive
                .iter()
                .rev()
                .find(|d| d.remote.is_none())
                .map(|d| d.name.clone())
                .unwrap_or_else(|| "*scratch*".to_string())
        } else {
            self.active.name.clone()
        };
        if active_ws_has_visible_tab || active_is_remote {
            self.promote_single_workspace_primary_buffers_to_tab_groups(None);
            self.save_selected_pane();
            let cur = self.active_workspace_idx;
            if self.workspace_tabs[cur].host.is_local() {
                self.last_local_workspace_id = Some(self.workspace_tabs[cur].id);
            }
            self.workspace_tabs[cur].panes = std::mem::take(&mut self.panes);
            self.workspace_tabs[cur].layout =
                std::mem::replace(&mut self.layout, WindowLayout::Leaf(0));
            self.workspace_tabs[cur].selected_pane = self.selected_pane;
            self.workspace_tabs[cur].zoomed_pane = self.zoomed_pane;
            self.workspace_tabs[cur].last_pane = self.last_pane;
            self.workspace_tabs[cur].next_pane_id = self.next_pane_id;
            self.workspace_tabs[cur].winner = std::mem::take(&mut self.winner);

            let id = self.next_workspace_id;
            self.next_workspace_id += 1;
            self.workspace_tabs.push(WorkspaceTab {
                id,
                host: WorkspaceHost::Local,
                panes: Vec::new(),
                layout: WindowLayout::Leaf(0),
                selected_pane: 0,
                zoomed_pane: None,
                last_pane: None,
                next_pane_id: 1,
                winner: winner::Winner::default(),
                show_non_primary: false,
            });
            self.active_workspace_idx = self.workspace_tabs.len() - 1;
            self.last_local_workspace_id = Some(id);
        } else {
            self.workspace_tabs[self.active_workspace_idx].show_non_primary = false;
            self.winner = winner::Winner::default();
        }
        self.panes = vec![Pane::new(0, seed_buffer, 0, px(0.))];
        self.mark_pane_ephemeral(0);
        self.layout = WindowLayout::Leaf(0);
        self.selected_pane = 0;
        self.zoomed_pane = None;
        self.last_pane = None;
        self.next_pane_id = 1;
        self.pane_bounds.clear();
        self.pane_card_bounds.borrow_mut().clear();
        self.pane_drag = None;
        self.hovered_pane_title = None;
        self.hovered_pane_header = None;
    }

    /// Create a fresh title-bar workspace tab / tab group (`+` button on the
    /// far right of the title bar), defaulting to whatever buffer is configured
    /// by the `startup-buffer` setting (`"empty"`, `"terminal"`, `"prose"`, or
    /// `"scratch"`).
    ///
    /// When the active workspace tab contains only non-primary special buffers
    /// (such as `*scratch*`, `*Messages*`, `*welcome*`, or companion buffers),
    /// reuses that workspace tab in place so special buffers are never stranded
    /// as standalone title-bar tabs.
    pub fn new_workspace_tab(&mut self, cx: &mut Context<Self>) {
        self.new_workspace_tab_in_dir(None, cx);
    }

    /// Like [`Self::new_workspace_tab`], optionally seeding a new terminal tab
    /// group in `dir` (e.g. the caller shell's working directory when `macros`
    /// is invoked externally with no file arguments) instead of `$HOME`.
    pub(crate) fn new_workspace_tab_in_dir(
        &mut self,
        dir: Option<&std::path::Path>,
        cx: &mut Context<Self>,
    ) {
        let choice = cx
            .global::<crate::settings::Settings>()
            .startup_buffer()
            .trim()
            .to_ascii_lowercase();
        let action = match choice.as_str() {
            "terminal" | "term" => NewBufferMenuAction::Terminal,
            "scratch" => NewBufferMenuAction::Scratch,
            "prose" | "writer" => NewBufferMenuAction::NewProseBuffer,
            _ => NewBufferMenuAction::NewEmptyBuffer,
        };
        self.new_workspace_tab_with_action_in_dir(action, dir, cx);
    }

    /// Create a fresh title-bar workspace tab and populate it with the buffer
    /// described by `action` (used by both `+` quick-click and the `+`
    /// hold-click new-buffer dropdown menu).
    pub(crate) fn new_workspace_tab_with_action(
        &mut self,
        action: NewBufferMenuAction,
        cx: &mut Context<Self>,
    ) {
        self.new_workspace_tab_with_action_in_dir(action, None, cx);
    }

    fn new_workspace_tab_with_action_in_dir(
        &mut self,
        action: NewBufferMenuAction,
        dir: Option<&std::path::Path>,
        cx: &mut Context<Self>,
    ) {
        if self.multiplexer_client_new_tab_group(&action, dir) {
            self.context_menu = None;
            self.buffer_switcher_fold_menu();
            cx.notify();
            return;
        }
        self.prepare_new_workspace_tab();
        let new_tab_start_dir = || {
            dir.filter(|p| p.is_dir())
                .map(|p| p.to_string_lossy().into_owned())
                .or_else(|| crate::runtime::home_dir().map(|p| p.to_string_lossy().into_owned()))
                .unwrap_or_default()
        };
        match action {
            NewBufferMenuAction::NewEmptyBuffer => {
                self.new_empty_buffer(cx);
                self.clear_pane_ephemeral(0);
            }
            NewBufferMenuAction::NewGridBuffer => {
                self.new_grid_buffer(cx);
                self.clear_pane_ephemeral(0);
            }
            NewBufferMenuAction::NewProseBuffer => {
                self.new_prose_buffer(cx);
                self.clear_pane_ephemeral(0);
            }
            NewBufferMenuAction::Terminal => {
                // Keep pane 0 ephemeral so the dispatched terminal replaces it
                // in place. New workspace tabs opened from the title-bar "+"
                // button start in `$HOME` (`%USERPROFILE%` on Windows); CLI
                // launches pass the caller shell's working directory when
                // available.
                let start_dir = new_tab_start_dir();
                self.script
                    .dispatch_action("term-in-directory", Some(&start_dir));
            }
            NewBufferMenuAction::Scratch => {
                self.open_scratch_buffer(cx);
                self.clear_pane_ephemeral(0);
                self.workspace_tabs[self.active_workspace_idx].show_non_primary = true;
            }
            NewBufferMenuAction::Welcome => {
                // Show `*welcome*` immediately (creating a placeholder if not
                // yet rendered so the new tab shows it with zero flicker and
                // stays reusable), then dispatch `welcome` to render/refresh.
                if self.has_buffer("*welcome*") {
                    self.switch_to_buffer_in_current_pane("*welcome*", true, cx);
                } else {
                    self.switch_to_doc(make_special_document(
                        "*welcome*".into(),
                        "welcome-mode",
                        "",
                    ));
                    self.after_activation(true, cx);
                }
                self.clear_pane_ephemeral(0);
                self.script.dispatch_action("welcome", None);
            }
            NewBufferMenuAction::TermProgram(program) => {
                // Keep pane 0 ephemeral so `term-open-in-directory` replaces it
                // in place. Start in `$HOME` (or CLI `dir`), matching `+` ->
                // Terminal and remote `NewTabGroup`, rather than inheriting the
                // previous tab group's directory or a sticky perspective.
                let start_dir = new_tab_start_dir();
                self.script
                    .dispatch_action_args("term-open-in-directory", vec![program, start_dir]);
            }
            NewBufferMenuAction::Command { name, arg } => {
                // Keep pane 0 ephemeral so whatever buffer the command opens
                // replaces it in place.
                self.publish_point();
                self.script.dispatch_action(&name, arg.as_deref());
            }
        }
        self.sync_tab_groups();
        cx.notify();
    }

    /// Switch to the workspace tab with id `tab_id`, restoring its entire
    /// split-pane layout and focused buffer.
    pub fn switch_workspace_tab(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.cancel_split_button_hold();
        self.buffer_switcher_fold_menu();
        let Some(target_idx) = self.workspace_tabs.iter().position(|w| w.id == tab_id) else {
            return;
        };
        if target_idx == self.active_workspace_idx {
            return;
        }
        self.swap_workspace_tab_state(target_idx);
        self.sync_active_buffer_to_selected_pane(cx);
        // Deliberately switching workspace tabs should let `buffer-select-hook`
        // (e.g. `perspective-follow`) track the target tab group's project
        // without altering the tab group's `show_non_primary` visibility flag.
        self.run_hook("buffer-select-hook");
        self.sync_tab_groups();
        cx.notify();
    }

    /// Cycle to the next workspace tab group (wrapping).
    pub fn next_workspace_tab(&mut self, cx: &mut Context<Self>) {
        if let Some((alias, group_id)) = self
            .active_remote_tab_group()
            .map(|(a, g)| (a.to_string(), g))
        {
            if let Some(next_id) = self.adjacent_remote_tab_group_id(&alias, group_id, 1) {
                self.multiplexer_open_remote_tab_group(&alias, next_id, None, cx);
                return;
            }
            self.echo("Only one tab group", cx);
            return;
        }
        let ids = self.same_host_workspace_tab_ids();
        if ids.len() <= 1 {
            self.echo("Only one tab group", cx);
            return;
        }
        let active_id = self.workspace_tabs[self.active_workspace_idx].id;
        let pos = ids.iter().position(|&id| id == active_id).unwrap_or(0);
        let id = ids[(pos + 1) % ids.len()];
        self.switch_workspace_tab(id, cx);
    }

    /// Cycle to the previous workspace tab group (wrapping).
    pub fn previous_workspace_tab(&mut self, cx: &mut Context<Self>) {
        if let Some((alias, group_id)) = self
            .active_remote_tab_group()
            .map(|(a, g)| (a.to_string(), g))
        {
            if let Some(prev_id) = self.adjacent_remote_tab_group_id(&alias, group_id, -1) {
                self.multiplexer_open_remote_tab_group(&alias, prev_id, None, cx);
                return;
            }
            self.echo("Only one tab group", cx);
            return;
        }
        let ids = self.same_host_workspace_tab_ids();
        let len = ids.len();
        if len <= 1 {
            self.echo("Only one tab group", cx);
            return;
        }
        let active_id = self.workspace_tabs[self.active_workspace_idx].id;
        let pos = ids.iter().position(|&id| id == active_id).unwrap_or(0);
        let id = ids[(pos + len - 1) % len];
        self.switch_workspace_tab(id, cx);
    }

    /// Close the currently focused workspace tab group.
    pub fn close_active_workspace_tab(&mut self, cx: &mut Context<Self>) {
        if let Some(ws) = self.workspace_tabs.get(self.active_workspace_idx) {
            let id = ws.id;
            self.close_workspace_tab(id, cx);
        }
    }

    /// Switch to workspace tab `tab_id` (if not already active) and focus
    /// `pane_id` inside it (invoked when clicking a buffer row in a tab's hover
    /// popover).
    pub fn activate_workspace_pane(&mut self, tab_id: u64, pane_id: usize, cx: &mut Context<Self>) {
        self.switch_workspace_tab(tab_id, cx);
        if self.pane(pane_id).is_some() {
            self.select_pane(pane_id, cx);
        }
    }

    /// Close workspace tab `tab_id`, killing the buffers exclusive to it. When
    /// multiple workspace tabs exist, removes that workspace tab and switches to
    /// an adjacent one; when only one workspace tab remains, closes its active
    /// buffer cleanly.
    pub fn close_workspace_tab(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.buffer_switcher_fold_menu();
        let Some(idx) = self.workspace_tabs.iter().position(|w| w.id == tab_id) else {
            return;
        };
        let closing_host = self.workspace_tabs[idx]
            .host
            .remote_alias()
            .map(str::to_string);
        let same_host_indices: Vec<usize> = self
            .workspace_tabs
            .iter()
            .enumerate()
            .filter(|(_, w)| w.host.remote_alias() == closing_host.as_deref())
            .map(|(i, _)| i)
            .collect();
        if same_host_indices.len() <= 1 {
            let name = self.active.name.clone();
            self.kill_buffer_named_confirming(&name, cx);
            return;
        }
        // Gather buffers displayed in the closing workspace that are not shown
        // in any other workspace tab.
        let closing_buffers: Vec<String> = {
            let panes = if idx == self.active_workspace_idx {
                &self.panes
            } else {
                &self.workspace_tabs[idx].panes
            };
            let mut names = Vec::new();
            for p in panes {
                if !names.contains(&p.buffer) {
                    names.push(p.buffer.clone());
                }
            }
            names
        };
        let other_buffers: std::collections::HashSet<String> = self
            .workspace_tabs
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != idx)
            .flat_map(|(i, ws)| {
                let panes = if i == self.active_workspace_idx {
                    &self.panes
                } else {
                    &ws.panes
                };
                panes.iter().map(|p| p.buffer.clone())
            })
            .collect();
        let exclusive: Vec<String> = closing_buffers
            .into_iter()
            .filter(|b| !other_buffers.contains(b))
            .collect();

        // Guard any unsaved file/grid buffer before dropping the workspace tab.
        for name in &exclusive {
            if self.doc(name).is_some_and(|d| {
                !buffers::is_terminal_doc(d) && d.modified && (d.path.is_some() || d.grid.is_some())
            }) {
                self.switch_workspace_tab(tab_id, cx);
                self.kill_buffer_named_confirming(name, cx);
                return;
            }
        }

        if idx == self.active_workspace_idx {
            let pos = same_host_indices
                .iter()
                .position(|&i| i == idx)
                .unwrap_or(0);
            let neighbor = if pos > 0 {
                same_host_indices[pos - 1]
            } else {
                same_host_indices[1]
            };
            self.swap_workspace_tab_state(neighbor);
            self.sync_active_buffer_to_selected_pane(cx);
        }
        self.workspace_tabs.remove(idx);
        if idx < self.active_workspace_idx {
            self.active_workspace_idx -= 1;
        }
        for name in exclusive {
            if !matches!(name.as_str(), "*scratch*" | "*Messages*") && self.has_buffer(&name) {
                self.kill_buffer_named(&name, cx);
            }
        }
        self.sync_tab_groups();
        cx.notify();
    }

    /// Close and kill the active buffer without prompting (used by Ex `:q` /
    /// `:q!` / `:wq` / `:wq!` after their own modified-buffer checks when
    /// another real buffer remains open):
    /// - In a split pane with no previous buffer in its pane history, collapse
    ///   the split and kill the buffer.
    /// - In a sole-pane workspace tab among multiple workspace tabs with no
    ///   previous buffer in its pane history, close the tab (switching to an
    ///   adjacent tab) and kill the buffer.
    /// - Otherwise, kill the active buffer in place.
    pub(super) fn close_active_buffer_without_confirm(&mut self, cx: &mut Context<Self>) {
        let pane_has_prev = self.pane_previous_buffer(self.selected_pane).is_some();
        if self.layout.leaves().len() >= 2 && !pane_has_prev {
            let killed = self.active.name.clone();
            self.close_pane_if_not_sole(self.selected_pane, cx);
            if self.has_buffer(&killed) {
                self.kill_buffer_named(&killed, cx);
            }
            return;
        }
        let cur_host = self
            .active_workspace_host()
            .remote_alias()
            .map(str::to_string);
        let same_host_indices: Vec<usize> = self
            .workspace_tabs
            .iter()
            .enumerate()
            .filter(|(_, w)| w.host.remote_alias() == cur_host.as_deref())
            .map(|(i, _)| i)
            .collect();
        if same_host_indices.len() > 1 && self.layout.leaves().len() < 2 && !pane_has_prev {
            let killed = self.active.name.clone();
            let idx = self.active_workspace_idx;
            let pos = same_host_indices
                .iter()
                .position(|&i| i == idx)
                .unwrap_or(0);
            let neighbor = if pos > 0 {
                same_host_indices[pos - 1]
            } else {
                same_host_indices[1]
            };
            self.swap_workspace_tab_state(neighbor);
            self.sync_active_buffer_to_selected_pane(cx);
            self.workspace_tabs.remove(idx);
            if idx < self.active_workspace_idx {
                self.active_workspace_idx -= 1;
            }
            if self.has_buffer(&killed) {
                self.kill_buffer_named(&killed, cx);
            }
            self.sync_tab_groups();
            cx.notify();
            return;
        }
        self.kill_active_buffer(cx);
    }

    /// Most recent live buffer previously displayed in `pane_id` (within the
    /// active workspace's host domain) that is not currently displayed in any
    /// other pane (or in `pane_id` itself).
    pub(super) fn pane_previous_buffer(&self, pane_id: usize) -> Option<String> {
        let pane = self.pane(pane_id)?;
        let cur_host = self.active_workspace_host().remote_alias();
        pane.history
            .iter()
            .rev()
            .find(|name| {
                **name != pane.buffer
                    && self.doc_by_name(name).is_some_and(|d| {
                        d.remote.as_deref().map(|r| r.host_alias.as_str()) == cur_host
                    })
                    && !self
                        .panes
                        .iter()
                        .any(|other| other.id != pane_id && other.buffer == **name)
            })
            .cloned()
    }

    /// The [`Document`] pane `id` displays: the live active buffer for the
    /// selected pane (and any pane showing the active buffer), else the pane's
    /// inactive document — falling back to the active one if it can't be found.
    pub(super) fn pane_doc(&self, id: usize) -> &Document {
        match self.pane(id) {
            Some(p) if p.buffer != self.active.name => {
                self.inactive_doc(&p.buffer).unwrap_or(&self.active)
            }
            _ => &self.active,
        }
    }

    /// Whether pane `id` is the selected window (where editing/cursor live).
    pub fn pane_is_selected(&self, id: usize) -> bool {
        id == self.selected_pane
    }

    /// The buffer a pane displays: the live active buffer for the selected pane
    /// (and any pane showing the active buffer), else the inactive [`Document`].
    pub fn pane_buffer(&self, id: usize) -> &Buffer {
        &self.pane_doc(id).buffer
    }

    /// The pane's major (topmost) mode name, resolved like [`pane_buffer`] so an
    /// inactive pane reports its own buffer's mode. Drives per-major-mode display
    /// options such as line numbers (`Self::line_numbers_for`).
    pub fn pane_major_mode(&self, id: usize) -> Option<&str> {
        self.pane_doc(id).modes.names().last().copied()
    }

    pub fn pane_point(&self, id: usize) -> usize {
        if id == self.selected_pane {
            self.cursor_offset()
        } else {
            self.pane(id).map_or(0, |p| p.point)
        }
    }

    pub fn pane_selection(&self, id: usize) -> Range<usize> {
        if id == self.selected_pane {
            // Block-wise Visual draws its own rectangular highlight
            // (`pane_visual_block`), so suppress the contiguous range here.
            if matches!(self.evil, EvilState::VisualBlock) || self.rect_mark_active() {
                return 0..0;
            }
            // Inclusive of the grapheme under the block cursor in evil Visual.
            self.visual_region()
        } else {
            0..0
        }
    }

    pub fn pane_scroll(&self, id: usize) -> Pixels {
        if id == self.selected_pane {
            self.active.scroll_offset
        } else {
            self.pane(id).map_or(px(0.), |p| p.scroll)
        }
    }

    pub fn pane_highlights(&self, id: usize, range: Range<usize>) -> Vec<HlSpan> {
        let doc = self.pane_doc(id);
        match &doc.highlighter {
            Some(h) => h.spans_in(doc.buffer.rope(), range),
            None => Vec::new(),
        }
    }

    /// Virtual suffix text + face for `line` (selected/active buffer only).
    pub fn line_suffix(&self, line: usize) -> Option<(&str, &str)> {
        self.active
            .overlays
            .suffixes
            .get(&line)
            .map(|(t, f)| (t.as_ref(), f.as_ref()))
    }

    /// Whole-line face override for a pane (only the selected/active buffer
    /// carries Scheme-set line faces today).
    pub fn pane_line_face(&self, id: usize, line: usize) -> Option<&str> {
        self.pane_line_faces(id)
            .get(&line)
            .map(SharedString::as_ref)
    }

    /// The line-face map for pane `id` — the live one if selected, else the
    /// pane's inactive document (so a special buffer keeps its colors when it's
    /// not the focused window — e.g. a tree sidebar).
    pub(super) fn pane_line_faces(&self, id: usize) -> &HashMap<usize, SharedString> {
        &self.pane_doc(id).line_faces
    }

    /// Per-line icons `(char_col, asset_name, tint_face)` for pane `id` — same
    /// active/inactive resolution as the faces. A `None` face means "use the
    /// line's face".
    pub fn pane_line_icons(
        &self,
        id: usize,
        line: usize,
    ) -> impl Iterator<Item = (usize, &str, Option<&str>)> {
        let icons = &self.pane_doc(id).line_icons;
        icons
            .get(&line)
            .into_iter()
            .flatten()
            .map(|(col, name, face)| (*col, name.as_ref(), face.as_ref().map(SharedString::as_ref)))
    }

    /// Gutter dot faces (breakpoint signs, `set-gutter-dot`) for pane `id` —
    /// same active/inactive resolution as the faces, so a source file keeps
    /// its breakpoint dots in an unfocused window.
    pub fn pane_gutter_dots(&self, id: usize) -> &HashMap<usize, SharedString> {
        &self.pane_doc(id).gutter_dots
    }

    /// Working-tree-vs-HEAD gutter marks for pane `id` (git-gutter / diff-hl),
    /// resolved active/inactive like the line faces so an unfocused window keeps
    /// its file's marks.
    pub fn pane_diff_marks(&self, id: usize) -> &HashMap<usize, DiffMark> {
        &self.pane_doc(id).diff_marks
    }

    pub fn pane_diagnostics(&self, id: usize) -> Vec<Diagnostic> {
        if id == self.selected_pane {
            self.active_diagnostics()
        } else {
            Vec::new()
        }
    }

    /// Record a pane's painted bounds (called by every pane's element each
    /// frame) so clicks can be routed to the pane under the cursor.
    pub fn report_pane_bounds(&mut self, id: usize, bounds: Bounds<Pixels>) {
        match self.pane_bounds.iter_mut().find(|(pid, _)| *pid == id) {
            Some(entry) => entry.1 = bounds,
            None => self.pane_bounds.push((id, bounds)),
        }
    }

    /// The pane whose painted bounds contain `pos` (existing panes only).
    pub(super) fn pane_at_position(&self, pos: Point<Pixels>) -> Option<usize> {
        let zoomed = self.zoomed_pane();
        self.pane_bounds
            .iter()
            .find(|(id, b)| {
                zoomed.is_none_or(|z| *id == z)
                    && b.contains(&pos)
                    && self.panes.iter().any(|p| p.id == *id)
            })
            .map(|(id, _)| *id)
    }

    /// Hit-test a dragged buffer at window coordinate `pos` against all other
    /// live pane cards, returning the target pane id and split edge.
    pub(super) fn pane_drag_target_at(
        &self,
        source_pane: usize,
        pos: Point<Pixels>,
    ) -> Option<(usize, DropZone)> {
        if self.zoomed_pane().is_some() {
            return None;
        }
        let card_bounds = self.pane_card_bounds.borrow();
        if let Some((&id, &bounds)) = card_bounds.iter().find(|&(&id, b)| {
            id != source_pane && b.contains(&pos) && self.panes.iter().any(|p| p.id == id)
        }) {
            return Some((id, drop_zone_for_point(bounds, pos)));
        }
        drop(card_bounds);
        // Fallback for headless tests that populate `pane_bounds` directly.
        self.pane_bounds
            .iter()
            .find(|(id, b)| {
                *id != source_pane && b.contains(&pos) && self.panes.iter().any(|p| p.id == *id)
            })
            .map(|&(id, bounds)| (id, drop_zone_for_point(bounds, pos)))
    }

    /// Move `source_pane` to split `target_pane` along `zone` (left/right/top/bottom)
    /// and keep focus on `source_pane`.
    pub(super) fn move_pane_to_split(
        &mut self,
        source_pane: usize,
        target_pane: usize,
        zone: DropZone,
        cx: &mut Context<Self>,
    ) {
        if source_pane == target_pane
            || self.pane(source_pane).is_none()
            || self.pane(target_pane).is_none()
        {
            return;
        }
        self.clear_zoom();
        let layout = std::mem::replace(&mut self.layout, WindowLayout::Leaf(source_pane));
        self.layout = layout.move_to_split(source_pane, target_pane, zone);
        self.select_pane(source_pane, cx);
        self.sync_tab_groups();
        cx.notify();
    }

    /// Save the live point/scroll into the selected pane before leaving it.
    pub(super) fn save_selected_pane(&mut self) {
        let (point, scroll) = (self.cursor_offset(), self.active.scroll_offset);
        let selected = self.selected_pane;
        if let Some(pane) = self.panes.iter_mut().find(|p| p.id == selected) {
            pane.point = point;
            pane.scroll = scroll;
        }
    }

    /// Split the selected pane along `axis` and open a fresh terminal buffer in
    /// the newly created pane (replacing `*welcome*` in place when it is the
    /// sole disposable placeholder pane).
    pub(super) fn split_window_with_terminal(&mut self, axis: SplitAxis, cx: &mut Context<Self>) {
        self.split_window_with_terminal_ratio(axis, 0.5, cx);
    }

    /// Like [`Self::split_window_with_terminal`], keeping `ratio` for the
    /// existing pane.
    pub(super) fn split_window_with_terminal_ratio(
        &mut self,
        axis: SplitAxis,
        ratio: f32,
        cx: &mut Context<Self>,
    ) {
        if self.multiplexer_client_split_pane(
            Some(self.selected_pane),
            axis,
            Some(ratio),
            Some("term"),
        ) {
            cx.notify();
            return;
        }
        if self.panes.len() == 1 && self.active.name == "*welcome*" {
            self.mark_pane_ephemeral(self.selected_pane);
            self.publish_point();
            self.script.dispatch_action("term", None);
            return;
        }
        let new_id = self.next_pane_id;
        self.split_window_ratio(axis, ratio, cx);
        self.mark_pane_ephemeral(new_id);
        self.select_pane(new_id, cx);
        self.publish_point();
        self.script.dispatch_action("term", None);
    }

    /// `C-x 2` / `C-x 3`: split the selected window, the new pane cloning the
    /// current buffer/point/scroll.
    pub(super) fn split_window(&mut self, axis: SplitAxis, cx: &mut Context<Self>) {
        self.split_window_ratio(axis, 0.5, cx);
    }

    /// Like `split_window`, but the existing (selected) pane keeps `ratio` of the
    /// extent — e.g. 0.25 for a narrow sidebar created by `open-file-other-window`.
    pub(super) fn split_window_ratio(
        &mut self,
        axis: SplitAxis,
        ratio: f32,
        cx: &mut Context<Self>,
    ) {
        if !self.suppress_tab_group_shift
            && self.multiplexer_client_split_pane(
                Some(self.selected_pane),
                axis,
                Some(ratio),
                Some("same"),
            )
        {
            cx.notify();
            return;
        }
        self.split_window_ratio_local(axis, ratio, cx);
    }

    /// Always split the local pane tree directly without forwarding to a remote
    /// multiplexer host (used by host-side split handling and local context-menu
    /// "Open in Split").
    pub(super) fn split_window_ratio_local(
        &mut self,
        axis: SplitAxis,
        ratio: f32,
        cx: &mut Context<Self>,
    ) {
        // Same bounds every other split path uses; NaN falls back to even.
        let ratio = if ratio.is_finite() {
            ratio.clamp(0.1, 0.9)
        } else {
            0.5
        };
        self.save_selected_pane();
        let new_id = self.next_pane_id;
        self.next_pane_id += 1;
        let buffer = self
            .pane(self.selected_pane)
            .map_or_else(|| self.active.name.clone(), |p| p.buffer.clone());
        self.panes.push(Pane::new(
            new_id,
            buffer,
            self.cursor_offset(),
            self.active.scroll_offset,
        ));
        self.clear_zoom();
        let layout = std::mem::replace(&mut self.layout, WindowLayout::Leaf(self.selected_pane));
        self.layout = layout.split(self.selected_pane, axis, new_id, ratio);
        self.sync_tab_groups();
        cx.notify();
    }

    /// `C-x o`: select the next pane in cycle order, activating its buffer.
    pub(super) fn other_window(&mut self, cx: &mut Context<Self>) {
        self.cycle_window(1, cx);
    }

    /// Select the window `step` places along the layout order (wrapping).
    fn cycle_window(&mut self, step: isize, cx: &mut Context<Self>) {
        let leaves = self.layout.leaves();
        if leaves.len() < 2 {
            return;
        }
        let pos = leaves
            .iter()
            .position(|&id| id == self.selected_pane)
            .unwrap_or(0);
        let next = (pos as isize + step).rem_euclid(leaves.len() as isize) as usize;
        self.select_pane(leaves[next], cx);
    }

    /// Make pane `id` the selected window: save the old pane, activate the
    /// target's buffer if different, and restore the target's point/scroll.
    pub(super) fn select_pane(&mut self, id: usize, cx: &mut Context<Self>) {
        // An id that no longer names a pane (a stale `select-window` queued
        // before its window was deleted) must not become the selection: no
        // pane would then own the cursor or the keyboard.
        if id == self.selected_pane || self.pane(id).is_none() {
            return;
        }
        self.save_selected_pane();
        self.last_pane = Some(self.selected_pane);
        if self.zoomed_pane.is_some_and(|z| z != id) {
            self.clear_zoom();
        }
        let target_buffer = self.pane(id).map(|p| p.buffer.clone()).unwrap_or_default();
        let restore = self.pane(id).map(|p| (p.point, p.scroll));
        self.selected_pane = id;
        if target_buffer != self.active.name && !target_buffer.is_empty() {
            // Pane focus moving is not a deliberate buffer switch: the
            // perspectives title bar must not follow a window dance (e.g.
            // compile re-selecting panes) into another project.
            self.switch_to_buffer_ex(&target_buffer, false, cx);
        }
        if let Some((point, scroll)) = restore {
            // The saved point may sit inside a multibyte char of the current
            // text (another window edited the buffer meanwhile): snap it.
            let point = crate::script::snap_byte(self.active.buffer.rope(), point);
            self.move_to(point, cx);
            self.active.scroll_offset = scroll;
        }
        self.multiplexer_host_on_tab_groups_changed();
        cx.notify();
    }

    /// `C-w h/j/k/l`, `windmove-*`: select the window in a direction.
    pub(super) fn window_move(&mut self, dir: Dir, cx: &mut Context<Self>) {
        match self.layout.neighbor(self.selected_pane, dir) {
            Some(id) => self.select_pane(id, cx),
            None => self.echo("No window in that direction", cx),
        }
    }

    /// `C-w W`: the previous window in cycle order.
    pub(super) fn previous_window(&mut self, cx: &mut Context<Self>) {
        self.cycle_window(-1, cx);
    }

    /// `C-w p`: the previously selected window.
    pub(super) fn last_window(&mut self, cx: &mut Context<Self>) {
        match self.last_pane.filter(|id| self.pane(*id).is_some()) {
            Some(id) => self.select_pane(id, cx),
            None => self.echo("No previous window", cx),
        }
    }

    /// `C-w t` / `C-w b`: the top-left / bottom-right window.
    pub(super) fn window_corner(&mut self, last: bool, cx: &mut Context<Self>) {
        let leaves = self.layout.leaves();
        let target = if last { leaves.last() } else { leaves.first() };
        if let Some(&id) = target {
            self.select_pane(id, cx);
        }
    }

    /// Reset the split at `path` back to its default proportion (double-click
    /// on the divider gap between two buffers).
    pub(super) fn reset_split_ratio(&mut self, path: &[Child], cx: &mut Context<Self>) {
        if self.layout.reset_ratio_at(path) {
            cx.notify();
        }
    }

    /// `C-w =` / `balance-windows`.
    pub(super) fn balance_windows(&mut self, cx: &mut Context<Self>) {
        self.clear_zoom();
        self.layout.balance();
        cx.notify();
    }

    /// `C-w _` (height) / `C-w |` (width).
    pub(super) fn maximize_window(&mut self, axis: SplitAxis, cx: &mut Context<Self>) {
        self.clear_zoom();
        self.layout.maximize(self.selected_pane, axis);
        cx.notify();
    }

    /// `C-w H/J/K/L`: move the window to the far left/bottom/top/right.
    pub(super) fn move_window_far(&mut self, dir: Dir, cx: &mut Context<Self>) {
        self.clear_zoom();
        let cur = self.selected_pane;
        let layout = std::mem::replace(&mut self.layout, WindowLayout::Leaf(cur));
        self.layout = layout.move_far(cur, dir);
        cx.notify();
    }

    /// `C-w x`: exchange this window with the next one (the cursor stays with
    /// its buffer, which moves to the other place).
    pub(super) fn exchange_window(&mut self, cx: &mut Context<Self>) {
        let leaves = self.layout.leaves();
        if leaves.len() < 2 {
            return;
        }
        self.clear_zoom();
        let cur = self.selected_pane;
        let pos = leaves.iter().position(|&id| id == cur).unwrap_or(0);
        let other = leaves[(pos + 1) % leaves.len()];
        let map = HashMap::from([(cur, other), (other, cur)]);
        self.layout.relabel(&map);
        cx.notify();
    }

    /// `C-w r` / `C-w R`: rotate the windows (their places shift by one).
    pub(super) fn rotate_windows(&mut self, downward: bool, cx: &mut Context<Self>) {
        let leaves = self.layout.leaves();
        let n = leaves.len();
        if n < 2 {
            return;
        }
        self.clear_zoom();
        // The window at place i moves to place i+1 (downward) or i-1.
        let map: HashMap<usize, usize> = (0..n)
            .map(|i| {
                let from = if downward {
                    (i + n - 1) % n
                } else {
                    (i + 1) % n
                };
                (leaves[i], leaves[from])
            })
            .collect();
        self.layout.relabel(&map);
        cx.notify();
    }

    /// `C-w n` / `:new`: split and edit a new, empty buffer.
    pub(super) fn new_window_buffer(&mut self, axis: SplitAxis, cx: &mut Context<Self>) {
        if self.multiplexer_client_split_pane(Some(self.selected_pane), axis, None, Some("new")) {
            cx.notify();
            return;
        }
        self.split_window_ratio_local(axis, 0.5, cx);
        let mut n = 1;
        let name = loop {
            let candidate = if n == 1 {
                "[No Name]".to_string()
            } else {
                format!("[No Name]<{n}>")
            };
            if !self.has_buffer(&candidate) {
                break candidate;
            }
            n += 1;
        };
        // Show the new buffer in the NEW pane (the split's second half).
        let leaves = self.layout.leaves();
        if let Some(&newest) = leaves.iter().max() {
            self.mark_pane_ephemeral(newest);
            self.select_pane(newest, cx);
        }
        self.switch_to_doc(make_document(name, None, ""));
        cx.notify();
    }

    /// `:wincmd {c}` — the `C-w {c}` window command, by letter.
    pub(super) fn run_wincmd(&mut self, arg: &str, cx: &mut Context<Self>) {
        match arg.trim() {
            "h" => self.window_move(Dir::Left, cx),
            "j" => self.window_move(Dir::Down, cx),
            "k" => self.window_move(Dir::Up, cx),
            "l" => self.window_move(Dir::Right, cx),
            "w" => self.other_window(cx),
            "W" => self.previous_window(cx),
            "p" => self.last_window(cx),
            "t" => self.window_corner(false, cx),
            "b" => self.window_corner(true, cx),
            "s" | "S" => self.split_window(SplitAxis::Vertical, cx),
            "v" => self.split_window(SplitAxis::Horizontal, cx),
            "n" => self.new_window_buffer(SplitAxis::Vertical, cx),
            "c" | "q" => self.delete_window(cx),
            "o" => self.delete_other_windows(cx),
            "=" => self.balance_windows(cx),
            "_" => self.maximize_window(SplitAxis::Vertical, cx),
            "|" => self.maximize_window(SplitAxis::Horizontal, cx),
            "+" => self.resize_window(SplitAxis::Vertical, 0.05, cx),
            "-" => self.resize_window(SplitAxis::Vertical, -0.05, cx),
            ">" => self.resize_window(SplitAxis::Horizontal, 0.05, cx),
            "<" => self.resize_window(SplitAxis::Horizontal, -0.05, cx),
            "H" => self.move_window_far(Dir::Left, cx),
            "J" => self.move_window_far(Dir::Down, cx),
            "K" => self.move_window_far(Dir::Up, cx),
            "L" => self.move_window_far(Dir::Right, cx),
            "x" => self.exchange_window(cx),
            "r" => self.rotate_windows(true, cx),
            "R" => self.rotate_windows(false, cx),
            other => self.echo(format!("Unknown wincmd: {other}"), cx),
        }
    }

    /// Remove pane `pane_id` from the active workspace tab when at least one
    /// other pane remains. If `pane_id` is the selected pane, selects a
    /// neighbor; otherwise keeps the current selection untouched. Returns
    /// `true` when the pane was removed.
    pub(in crate::editor) fn close_pane_if_not_sole(
        &mut self,
        pane_id: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        let leaves = self.layout.leaves();
        if leaves.len() < 2 {
            return false;
        }
        let Some(pos) = leaves.iter().position(|&id| id == pane_id) else {
            return false;
        };
        let neighbor = leaves[if pos == 0 { 1 } else { pos - 1 }];
        let layout = std::mem::replace(&mut self.layout, WindowLayout::Leaf(neighbor));
        if let Some(l) = layout.remove(pane_id) {
            self.layout = l;
        }
        self.panes.retain(|p| p.id != pane_id);
        if self.zoomed_pane == Some(pane_id) || self.layout.leaves().len() < 2 {
            self.clear_zoom();
        }
        self.pane_bounds.retain(|(id, _)| *id != pane_id);
        self.pane_card_bounds.borrow_mut().remove(&pane_id);
        self.split_button_bounds
            .borrow_mut()
            .retain(|&(id, _), _| id != pane_id);
        if self.split_hold_pending.is_some_and(|(id, _)| id == pane_id) {
            self.cancel_split_button_hold();
        }
        if matches!(
            self.new_buffer_menu.target,
            NewBufferMenuTarget::SplitPane { pane_id: pid, .. } if pid == pane_id
        ) {
            self.new_buffer_menu_fold();
        }
        if self.hovered_pane_title == Some(pane_id) {
            self.hovered_pane_title = None;
        }
        if self.hovered_pane_header == Some(pane_id) {
            self.hovered_pane_header = None;
        }
        if self
            .pane_drag
            .as_ref()
            .is_some_and(|d| d.source_pane == pane_id)
        {
            self.pane_drag = None;
        }
        if self.selected_pane == pane_id {
            self.select_pane(neighbor, cx);
        } else {
            cx.notify();
        }
        if self.last_pane == Some(pane_id) {
            self.last_pane = None;
        }
        self.sync_tab_groups();
        true
    }

    /// Close every split pane displaying buffer `name` across both the active
    /// workspace tab and any inactive workspace tabs, leaving at least one pane
    /// in each workspace tab. Non-selected panes are closed before the selected
    /// pane so focus lands directly on a remaining pane displaying a different
    /// buffer (and never moves if the closed pane was not selected).
    pub(in crate::editor) fn close_panes_showing_buffer(
        &mut self,
        name: &str,
        cx: &mut Context<Self>,
    ) {
        let non_selected: Vec<usize> = self
            .layout
            .leaves()
            .into_iter()
            .filter(|&id| {
                id != self.selected_pane && self.pane(id).is_some_and(|p| p.buffer == name)
            })
            .collect();
        for id in non_selected {
            self.close_pane_if_not_sole(id, cx);
        }
        if self
            .pane(self.selected_pane)
            .is_some_and(|p| p.buffer == name)
        {
            self.close_pane_if_not_sole(self.selected_pane, cx);
        }

        let mut inactive_changed = false;
        for (idx, ws) in self.workspace_tabs.iter_mut().enumerate() {
            if idx == self.active_workspace_idx {
                continue;
            }
            let matching: Vec<usize> = {
                let leaves = ws.layout.leaves();
                let mut ids: Vec<usize> = leaves
                    .iter()
                    .copied()
                    .filter(|&id| {
                        id != ws.selected_pane
                            && ws.panes.iter().any(|p| p.id == id && p.buffer == name)
                    })
                    .collect();
                if ws
                    .panes
                    .iter()
                    .any(|p| p.id == ws.selected_pane && p.buffer == name)
                {
                    ids.push(ws.selected_pane);
                }
                ids
            };
            for pane_id in matching {
                let leaves = ws.layout.leaves();
                if leaves.len() < 2 {
                    break;
                }
                let Some(pos) = leaves.iter().position(|&id| id == pane_id) else {
                    continue;
                };
                let neighbor = leaves[if pos == 0 { 1 } else { pos - 1 }];
                let layout = std::mem::replace(&mut ws.layout, WindowLayout::Leaf(neighbor));
                if let Some(l) = layout.remove(pane_id) {
                    ws.layout = l;
                }
                ws.panes.retain(|p| p.id != pane_id);
                if ws.zoomed_pane == Some(pane_id) || ws.layout.leaves().len() < 2 {
                    ws.zoomed_pane = None;
                }
                if ws.selected_pane == pane_id {
                    ws.selected_pane = neighbor;
                }
                if ws.last_pane == Some(pane_id) {
                    ws.last_pane = None;
                }
                inactive_changed = true;
            }
        }
        if inactive_changed {
            self.sync_tab_groups();
            cx.notify();
        }
    }

    /// `C-x 0`: delete the selected window, selecting a neighbor.
    pub(super) fn delete_window(&mut self, cx: &mut Context<Self>) {
        if self.multiplexer_client_close_pane(self.selected_pane) {
            cx.notify();
            return;
        }
        if !self.close_pane_if_not_sole(self.selected_pane, cx) {
            self.echo("Can't delete the sole window", cx);
        }
    }

    /// `C-x 1`: delete all other windows, keeping the selected one.
    pub(super) fn delete_other_windows(&mut self, cx: &mut Context<Self>) {
        self.save_selected_pane();
        let keep = self.selected_pane;
        self.zoomed_pane = None;
        self.panes.retain(|p| p.id == keep);
        self.pane_card_bounds
            .borrow_mut()
            .retain(|&id, _| id == keep);
        self.split_button_bounds
            .borrow_mut()
            .retain(|&(id, _), _| id == keep);
        if self.split_hold_pending.is_some_and(|(id, _)| id != keep) {
            self.cancel_split_button_hold();
        }
        if matches!(
            self.new_buffer_menu.target,
            NewBufferMenuTarget::SplitPane { pane_id: pid, .. } if pid != keep
        ) {
            self.new_buffer_menu_fold();
        }
        if self.hovered_pane_title != Some(keep) {
            self.hovered_pane_title = None;
        }
        if self.hovered_pane_header != Some(keep) {
            self.hovered_pane_header = None;
        }
        self.pane_drag = None;
        self.layout = WindowLayout::Leaf(keep);
        self.sync_tab_groups();
        cx.notify();
    }

    /// Enlarge/shrink the selected window along an axis (Emacs `enlarge-window`
    /// etc.): nudge the nearest matching split's ratio toward/away from this pane.
    pub(super) fn resize_window(&mut self, axis: SplitAxis, delta: f32, cx: &mut Context<Self>) {
        let was_zoomed = self.zoomed_pane.is_some();
        self.clear_zoom();
        if self.layout.resize(self.selected_pane, axis, delta) || was_zoomed {
            cx.notify();
        }
    }

    /// Cancel any in-flight split-button press-and-hold timer.
    pub fn cancel_split_button_hold(&mut self) {
        self.split_hold_pending = None;
        self.split_hold_seq = self.split_hold_seq.wrapping_add(1);
    }

    /// Last painted window bounds of a pane header split button (for tests).
    #[cfg(test)]
    pub(crate) fn split_button_bounds_for_test(
        &self,
        pane_id: usize,
        axis: SplitAxis,
    ) -> Option<Bounds<Pixels>> {
        self.split_button_bounds
            .borrow()
            .get(&(pane_id, axis))
            .copied()
    }

    /// Active pane ids in the current workspace tab (for tests).
    #[cfg(test)]
    pub(crate) fn pane_ids_for_test(&self) -> Vec<usize> {
        self.layout.leaves()
    }

    /// Currently selected pane id (for tests).
    #[cfg(test)]
    pub(crate) fn selected_pane_for_test(&self) -> usize {
        self.selected_pane
    }

    /// Painted window bounds of a pane card (for tests).
    #[cfg(test)]
    pub(crate) fn pane_card_bounds_for_test(&self, pane_id: usize) -> Option<Bounds<Pixels>> {
        self.pane_card_bounds.borrow().get(&pane_id).copied()
    }

    /// Number of workspace tab groups (for tests).
    #[cfg(test)]
    pub(crate) fn workspace_tab_count_for_test(&self) -> usize {
        self.workspace_tabs.len()
    }

    /// Split a specific pane along `axis` (invoked from its header button),
    /// honoring the `split-action[:<mode>]` option:
    /// - `"term"` (default) or any other command name: focus the new split
    ///   pane and dispatch that command
    /// - `"same"` / `"clone"`: mirror the buffer
    /// - `"new"` / `"empty"`: open a fresh empty `[No Name]` buffer
    /// - `"scratch"`: switch the new pane to `*scratch*`
    pub(super) fn pane_header_split(
        &mut self,
        pane_id: usize,
        axis: SplitAxis,
        cx: &mut Context<Self>,
    ) {
        self.select_pane(pane_id, cx);
        let major = if self.pane_terminal_id(pane_id).is_some() {
            Some("term".to_string())
        } else {
            self.pane_major_mode(pane_id).map(str::to_string)
        };
        let action = cx
            .global::<crate::settings::Settings>()
            .split_action_for(major.as_deref())
            .to_string();
        if self.multiplexer_client_split_pane(Some(pane_id), axis, None, Some(action.trim())) {
            cx.notify();
            return;
        }
        // When `*welcome*` is the sole disposable startup screen, replace it
        // in place instead of stranding `*welcome*` beside a new split.
        let replace_welcome = self.panes.len() == 1 && self.active.name == "*welcome*";
        match action.trim() {
            "same" | "clone" => self.split_window(axis, cx),
            "new" | "empty" => {
                if replace_welcome {
                    self.mark_pane_ephemeral(pane_id);
                    self.new_empty_buffer(cx);
                    self.clear_pane_ephemeral(pane_id);
                } else {
                    self.new_window_buffer(axis, cx);
                }
            }
            "prose" | "writer" => {
                if replace_welcome {
                    self.mark_pane_ephemeral(pane_id);
                    self.new_prose_buffer(cx);
                    self.clear_pane_ephemeral(pane_id);
                } else {
                    let new_id = self.next_pane_id;
                    self.split_window(axis, cx);
                    self.mark_pane_ephemeral(new_id);
                    self.select_pane(new_id, cx);
                    self.new_prose_buffer(cx);
                    self.clear_pane_ephemeral(new_id);
                }
            }
            "scratch" => {
                if replace_welcome {
                    self.mark_pane_ephemeral(pane_id);
                    self.switch_to_buffer_in_current_pane("*scratch*", true, cx);
                    self.clear_pane_ephemeral(pane_id);
                } else {
                    let new_id = self.next_pane_id;
                    self.split_window(axis, cx);
                    self.mark_pane_ephemeral(new_id);
                    self.select_pane(new_id, cx);
                    self.switch_to_buffer_in_current_pane("*scratch*", true, cx);
                    self.clear_pane_ephemeral(new_id);
                }
            }
            cmd => {
                let cmd = match cmd {
                    "" | "new-terminal" => "term",
                    other => other,
                };
                if replace_welcome {
                    self.mark_pane_ephemeral(pane_id);
                    self.publish_point();
                    self.script.dispatch_action(cmd, None);
                } else {
                    let new_id = self.next_pane_id;
                    self.split_window(axis, cx);
                    self.mark_pane_ephemeral(new_id);
                    self.select_pane(new_id, cx);
                    self.publish_point();
                    self.script.dispatch_action(cmd, None);
                }
            }
        }
    }

    /// Split `pane_id` along `axis` and open the buffer described by `action`
    /// in the new split pane (invoked from a split button's press-and-hold
    /// new-buffer dropdown menu).
    pub(super) fn pane_header_split_with_action(
        &mut self,
        pane_id: usize,
        axis: SplitAxis,
        action: NewBufferMenuAction,
        cx: &mut Context<Self>,
    ) {
        if self.pane(pane_id).is_none() || !self.layout.contains(pane_id) {
            return;
        }
        self.select_pane(pane_id, cx);
        let remote_action = match &action {
            NewBufferMenuAction::NewEmptyBuffer => "empty".to_string(),
            NewBufferMenuAction::Terminal => "term".to_string(),
            NewBufferMenuAction::NewGridBuffer => "grid".to_string(),
            NewBufferMenuAction::NewProseBuffer => "prose".to_string(),
            NewBufferMenuAction::Scratch => "scratch".to_string(),
            NewBufferMenuAction::Welcome => "welcome".to_string(),
            NewBufferMenuAction::TermProgram(prog) => format!("program:{prog}"),
            NewBufferMenuAction::Command { name, arg } => match arg {
                Some(a) => format!("{name}\0{a}"),
                None => name.clone(),
            },
        };
        if self.multiplexer_client_split_pane(Some(pane_id), axis, None, Some(&remote_action)) {
            cx.notify();
            return;
        }
        // When `*welcome*` is the sole disposable startup screen, replace it
        // in place instead of stranding `*welcome*` beside a new split.
        let replace_welcome = self.panes.len() == 1 && self.active.name == "*welcome*";
        let target_id = if replace_welcome {
            self.mark_pane_ephemeral(pane_id);
            pane_id
        } else {
            let new_id = self.next_pane_id;
            self.split_window(axis, cx);
            self.mark_pane_ephemeral(new_id);
            self.select_pane(new_id, cx);
            new_id
        };
        match action {
            NewBufferMenuAction::NewEmptyBuffer => {
                self.new_empty_buffer(cx);
                self.clear_pane_ephemeral(target_id);
            }
            NewBufferMenuAction::NewGridBuffer => {
                self.new_grid_buffer(cx);
                self.clear_pane_ephemeral(target_id);
            }
            NewBufferMenuAction::NewProseBuffer => {
                self.new_prose_buffer(cx);
                self.clear_pane_ephemeral(target_id);
            }
            NewBufferMenuAction::Scratch => {
                self.open_scratch_buffer(cx);
                self.clear_pane_ephemeral(target_id);
            }
            NewBufferMenuAction::Welcome => {
                if self.has_buffer("*welcome*") {
                    self.switch_to_buffer_in_current_pane("*welcome*", true, cx);
                } else {
                    self.switch_to_doc(make_special_document(
                        "*welcome*".into(),
                        "welcome-mode",
                        "",
                    ));
                    self.after_activation(true, cx);
                }
                self.clear_pane_ephemeral(target_id);
                self.script.dispatch_action("welcome", None);
            }
            NewBufferMenuAction::Terminal => {
                self.publish_point();
                self.script.dispatch_action("term", None);
            }
            NewBufferMenuAction::TermProgram(program) => {
                self.publish_point();
                self.script.dispatch_action("term-open", Some(&program));
            }
            NewBufferMenuAction::Command { name, arg } => {
                self.publish_point();
                self.script.dispatch_action(&name, arg.as_deref());
            }
        }
        self.sync_tab_groups();
        cx.notify();
    }

    /// Toggle `pane_id` between raw text view and `grid-mode` (invoked from the
    /// pane header's grid icon button — same as `C-c C-t` / `grid-toggle-view`).
    pub(super) fn pane_header_toggle_grid(&mut self, pane_id: usize, cx: &mut Context<Self>) {
        self.select_pane(pane_id, cx);
        if self.active.grid.is_some() {
            self.grid_view_as_text(cx);
        } else {
            self.grid_mode_from_text(cx);
        }
    }

    pub(super) fn pane_header_toggle_prose(&mut self, pane_id: usize, cx: &mut Context<Self>) {
        self.select_pane(pane_id, cx);
        self.prose_toggle_view(cx);
    }

    /// The currently zoomed pane in the active tab group, if zoom is active
    /// and still valid (more than one pane exists and the zoomed pane is in
    /// the layout).
    pub(super) fn zoomed_pane(&self) -> Option<usize> {
        let id = self.zoomed_pane?;
        (self.layout.leaves().len() > 1 && self.layout.contains(id) && self.pane(id).is_some())
            .then_some(id)
    }

    /// Exit pane zoom for the active tab group and reset stale painted bounds.
    fn clear_zoom(&mut self) {
        if self.zoomed_pane.take().is_some() {
            self.pane_bounds.clear();
            self.pane_card_bounds.borrow_mut().clear();
        }
    }

    /// Toggle full-frame zoom for `pane_id` within the active tab group
    /// (invoked from the pane header's zoom button). Zooming expands `pane_id`
    /// to fill the frame for this tab group while preserving the split layout;
    /// clicking it again restores the split layout.
    pub(super) fn pane_header_toggle_zoom(&mut self, pane_id: usize, cx: &mut Context<Self>) {
        if self.pane(pane_id).is_none() {
            return;
        }
        if self.zoomed_pane() == Some(pane_id) {
            self.clear_zoom();
            self.multiplexer_host_on_tab_groups_changed();
            cx.notify();
            return;
        }
        self.select_pane(pane_id, cx);
        if self.layout.leaves().len() < 2 {
            self.clear_zoom();
            return;
        }
        self.zoomed_pane = Some(pane_id);
        self.resizing = None;
        self.pane_drag = None;
        self.pane_bounds.retain(|(id, _)| *id == pane_id);
        self.pane_card_bounds
            .borrow_mut()
            .retain(|&id, _| id == pane_id);
        self.multiplexer_host_on_tab_groups_changed();
        cx.notify();
    }

    /// Remove `removed` from the active tab group's layout and pane metadata
    /// (without changing `selected_pane`). Caller must ensure `removed != self.selected_pane`.
    fn remove_active_pane_state(&mut self, removed: usize) {
        let layout = std::mem::replace(&mut self.layout, WindowLayout::Leaf(self.selected_pane));
        if let Some(l) = layout.remove(removed) {
            self.layout = l;
        }
        self.panes.retain(|p| p.id != removed);
        self.pane_bounds.retain(|(id, _)| *id != removed);
        self.pane_card_bounds.borrow_mut().remove(&removed);
        self.split_button_bounds
            .borrow_mut()
            .retain(|&(id, _), _| id != removed);
        if self.split_hold_pending.is_some_and(|(id, _)| id == removed) {
            self.cancel_split_button_hold();
        }
        if matches!(
            self.new_buffer_menu.target,
            NewBufferMenuTarget::SplitPane { pane_id: pid, .. } if pid == removed
        ) {
            self.new_buffer_menu_fold();
        }
        if self.last_pane == Some(removed) {
            self.last_pane = None;
        }
        if self.hovered_pane_title == Some(removed) {
            self.hovered_pane_title = None;
        }
        if self.hovered_pane_header == Some(removed) {
            self.hovered_pane_header = None;
        }
        if self
            .pane_drag
            .as_ref()
            .is_some_and(|d| d.source_pane == removed)
        {
            self.pane_drag = None;
        }
        if self.zoomed_pane == Some(removed) || self.layout.leaves().len() < 2 {
            self.clear_zoom();
        }
    }

    /// Remove `dead` panes from inactive workspace tab `idx`, dropping the tab
    /// group if zero panes remain. Returns `true` when the tab group itself was
    /// removed (so the caller should keep `idx` unchanged while iterating).
    pub(super) fn remove_inactive_workspace_panes(&mut self, idx: usize, dead: &[usize]) -> bool {
        let ws = &mut self.workspace_tabs[idx];
        for &removed in dead {
            let layout = std::mem::replace(&mut ws.layout, WindowLayout::Leaf(0));
            if let Some(l) = layout.remove(removed) {
                ws.layout = l;
            }
            ws.panes.retain(|p| p.id != removed);
            if ws.last_pane == Some(removed) {
                ws.last_pane = None;
            }
            if ws.zoomed_pane == Some(removed) {
                ws.zoomed_pane = None;
            }
        }
        if ws.panes.is_empty() {
            self.workspace_tabs.remove(idx);
            if idx < self.active_workspace_idx {
                self.active_workspace_idx -= 1;
            }
            true
        } else {
            if !ws.panes.iter().any(|p| p.id == ws.selected_pane) {
                ws.selected_pane = ws
                    .layout
                    .leaves()
                    .first()
                    .copied()
                    .unwrap_or(ws.panes[0].id);
            }
            if ws.layout.leaves().len() < 2 {
                ws.zoomed_pane = None;
            }
            false
        }
    }

    /// Collapse every pane displaying any buffer in `buffers` across both the
    /// active tab group (except `self.selected_pane`) and inactive workspace
    /// tab groups. Inactive workspace tab groups left with zero surviving panes
    /// are dropped.
    pub(super) fn close_panes_showing_buffers(
        &mut self,
        buffers: &std::collections::HashSet<&str>,
    ) {
        if buffers.is_empty() {
            return;
        }
        let active_dead: Vec<usize> = self
            .panes
            .iter()
            .filter(|p| p.id != self.selected_pane && buffers.contains(p.buffer.as_str()))
            .map(|p| p.id)
            .collect();
        for removed in active_dead {
            self.remove_active_pane_state(removed);
        }

        let mut idx = 0;
        while idx < self.workspace_tabs.len() {
            if idx == self.active_workspace_idx {
                idx += 1;
                continue;
            }
            let dead: Vec<usize> = self.workspace_tabs[idx]
                .panes
                .iter()
                .filter(|p| buffers.contains(p.buffer.as_str()))
                .map(|p| p.id)
                .collect();
            if dead.is_empty() || !self.remove_inactive_workspace_panes(idx, &dead) {
                idx += 1;
            }
        }
    }

    /// Collapse any non-selected pane showing `name` that has no other live
    /// previous buffer in its pane history (mirroring [`Self::pane_header_close`]
    /// for inactive panes and inactive workspace tab groups).
    pub(super) fn close_empty_panes_showing_buffer(&mut self, name: &str) {
        let active_dead: Vec<usize> = self
            .panes
            .iter()
            .filter(|p| {
                p.id != self.selected_pane
                    && p.buffer == name
                    && self.pane_previous_buffer(p.id).is_none()
            })
            .map(|p| p.id)
            .collect();
        for removed in active_dead {
            self.remove_active_pane_state(removed);
        }

        let mut idx = 0;
        while idx < self.workspace_tabs.len() {
            if idx == self.active_workspace_idx {
                idx += 1;
                continue;
            }
            let dead: Vec<usize> = {
                let ws_panes = &self.workspace_tabs[idx].panes;
                ws_panes
                    .iter()
                    .filter(|p| {
                        p.buffer == name
                            && !p.history.iter().rev().any(|prev| {
                                prev != name
                                    && self.has_buffer(prev)
                                    && !ws_panes
                                        .iter()
                                        .any(|other| other.id != p.id && other.buffer == *prev)
                            })
                    })
                    .map(|p| p.id)
                    .collect()
            };
            if dead.is_empty() || !self.remove_inactive_workspace_panes(idx, &dead) {
                idx += 1;
            }
        }
    }

    /// Close `pane_id`'s current buffer (always killing the buffer, never just
    /// hiding it):
    /// - When it is the sole window, kill the buffer (falling back to this
    ///   pane's previous buffer, global MRU, or `*scratch*`).
    /// - When other panes remain and this pane has another live, recently-used
    ///   buffer not already shown in another pane, kill the buffer and return
    ///   this pane to that previous buffer (keeping the split open).
    /// - Otherwise, kill the buffer and collapse the split pane.
    pub(super) fn pane_header_close(&mut self, pane_id: usize, cx: &mut Context<Self>) {
        self.select_pane(pane_id, cx);
        if self.multiplexer_client_close_pane(pane_id) {
            cx.notify();
            return;
        }
        if self.layout.leaves().len() < 2 {
            self.kill_buffer(cx);
            return;
        }
        if !is_dired_file_tree_doc(&self.active) && self.pane_previous_buffer(pane_id).is_some() {
            self.kill_buffer(cx);
        } else {
            self.kill_buffer_and_window(cx);
        }
    }

    /// Whether `pane_id` displays the dired file-tree sidebar buffer, whose
    /// buffer title bar renders only its left icon (no title text) and a single
    /// top-right close (`x`) button.
    pub(super) fn pane_has_minimal_icon_only_header(&self, pane_id: usize) -> bool {
        is_dired_file_tree_doc(self.pane_doc(pane_id))
    }

    /// Per-buffer title header bar inside a beveled buffer card: displays a
    /// width-responsive identity group on the left (icon, modal pill, buffer
    /// name, dirty/read-only marker) and contextual metadata + pane actions on
    /// the right (diagnostics, alerts, project/git, modes, grid/split/zoom/close).
    /// The dired file-tree view buffer (`*dired-sidebar*`) gets a minimal header
    /// with only its left icon (no title text) and a single top-right close
    /// (`x`) button.
    fn render_pane_header(
        &self,
        pane_id: usize,
        pane_count: usize,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = cx.global::<Theme>();
        let foreground = theme.foreground();
        let dark = theme.background().lightness < 0.5;
        let is_selected = pane_id == self.selected_pane;
        let is_zoomed = self.zoomed_pane() == Some(pane_id);
        let is_header_hovered = self.hovered_pane_header == Some(pane_id);
        let pane_doc = self.pane_doc(pane_id);
        let minimal_header = self.pane_has_minimal_icon_only_header(pane_id);
        let pane_icon = self.pane_tab_icon(pane_id);
        let pane_dimmed = pane_doc.remote.as_deref().is_some_and(|r| r.disconnected);

        let fallback_width = if pane_count > 1 && !is_zoomed {
            480.0
        } else {
            800.0
        };
        let pane_width_px = self
            .pane_card_bounds
            .borrow()
            .get(&pane_id)
            .map(|b| f32::from(b.size.width))
            .or_else(|| {
                self.pane_bounds
                    .iter()
                    .find(|(id, _)| *id == pane_id)
                    .map(|(_, b)| f32::from(b.size.width))
            })
            .unwrap_or(fallback_width);
        let header_layout = self.pane_header_layout(pane_id, pane_width_px);
        let tier = header_layout.tier;

        let title_fg = foreground.opacity(if is_selected { 0.94 } else { 0.58 });
        let muted_fg = foreground.opacity(if is_selected {
            if dark { 0.52 } else { 0.56 }
        } else if dark {
            0.34
        } else {
            0.38
        });
        let subtle_sep_fg = foreground.opacity(if dark { 0.16 } else { 0.14 });
        let error_fg = theme.color("diagnostic-error", foreground);
        let warning_fg = theme.color("diagnostic-warning", foreground);

        let render_header_item = |side: &'static str,
                                  idx: usize,
                                  item: &modeline::HeaderItemKind|
         -> gpui::AnyElement {
            let item_id = (
                SharedString::from(format!("pane-hdr-{side}-{idx}")),
                pane_id,
            );
            match item {
                modeline::HeaderItemKind::Pill {
                    label,
                    face,
                    tooltip,
                } => {
                    let pill_color = face
                        .as_ref()
                        .map(|f| theme.color(f, warning_fg))
                        .unwrap_or(warning_fg);
                    let mut el = div()
                        .id(item_id)
                        .flex_none()
                        .h(px(18.))
                        .max_w(px(140.))
                        .px(px(5.))
                        .rounded(px(4.))
                        .border_1()
                        .border_color(pill_color.opacity(if dark { 0.28 } else { 0.22 }))
                        .bg(pill_color.opacity(if dark { 0.16 } else { 0.12 }))
                        .flex()
                        .items_center()
                        .justify_center()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(10.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(pill_color)
                        .child(label.clone());
                    if let Some(tip) = tooltip {
                        el = el
                            .tooltip(pane_text_tooltip(tip.clone()))
                            .tooltip_show_delay(PANE_ICON_TOOLTIP_DELAY);
                    }
                    el.into_any_element()
                }
                modeline::HeaderItemKind::Title {
                    text,
                    face,
                    tooltip,
                } => {
                    let text_color = face
                        .as_ref()
                        .map(|f| {
                            theme
                                .color(f, title_fg)
                                .opacity(if is_selected { 0.96 } else { 0.62 })
                        })
                        .unwrap_or(title_fg);
                    let mut el = div()
                        .id(item_id)
                        .flex_initial()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(12.))
                        .font_weight(if is_selected {
                            gpui::FontWeight::MEDIUM
                        } else {
                            gpui::FontWeight::NORMAL
                        })
                        .text_color(text_color)
                        .child(text.clone());
                    if let Some(tip) = tooltip {
                        el = el
                            .tooltip(pane_text_tooltip(tip.clone()))
                            .tooltip_show_delay(PANE_ICON_TOOLTIP_DELAY);
                    }
                    el.into_any_element()
                }
                modeline::HeaderItemKind::Modified {
                    modified,
                    read_only,
                } => {
                    let mut group = div()
                        .flex_none()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.));
                    if *read_only {
                        group = group.child(
                            div()
                                .id(("pane-ro-lock", pane_id))
                                .flex_none()
                                .flex()
                                .items_center()
                                .tooltip(pane_icon_tooltip("Read-only buffer"))
                                .tooltip_show_delay(PANE_ICON_TOOLTIP_DELAY)
                                .child(
                                    gpui::svg()
                                        .path("icons/lock.svg")
                                        .size(px(11.))
                                        .text_color(muted_fg),
                                ),
                        );
                    }
                    if *modified {
                        let dot_color = warning_fg.opacity(if is_selected { 0.95 } else { 0.65 });
                        group = group.child(
                            div()
                                .id(("pane-modified-dot", pane_id))
                                .flex_none()
                                .size(px(6.5))
                                .rounded_full()
                                .bg(dot_color)
                                .tooltip(pane_icon_tooltip("Unsaved changes"))
                                .tooltip_show_delay(PANE_ICON_TOOLTIP_DELAY),
                        );
                    }
                    group.into_any_element()
                }
                modeline::HeaderItemKind::Diagnostics { errors, warnings } => {
                    let mut tip_parts = Vec::new();
                    if *errors > 0 {
                        tip_parts.push(if *errors == 1 {
                            "1 error".to_string()
                        } else {
                            format!("{errors} errors")
                        });
                    }
                    if *warnings > 0 {
                        tip_parts.push(if *warnings == 1 {
                            "1 warning".to_string()
                        } else {
                            format!("{warnings} warnings")
                        });
                    }
                    let mut diag_el = div()
                        .id(item_id)
                        .flex_none()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .text_size(px(11.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .tooltip(pane_text_tooltip(SharedString::from(tip_parts.join(", "))))
                        .tooltip_show_delay(PANE_ICON_TOOLTIP_DELAY);
                    if *errors > 0 {
                        diag_el = diag_el.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(3.5))
                                .text_color(error_fg)
                                .child(div().size(px(5.5)).rounded_full().bg(error_fg))
                                .child(format!("{errors}")),
                        );
                    }
                    if *warnings > 0 {
                        diag_el = diag_el.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(3.5))
                                .text_color(warning_fg)
                                .child(div().size(px(5.5)).rounded_full().bg(warning_fg))
                                .child(format!("{warnings}")),
                        );
                    }
                    diag_el.into_any_element()
                }
                modeline::HeaderItemKind::GitBranch {
                    branch,
                    face,
                    max_width_px,
                } => {
                    let base = face
                        .as_deref()
                        .map(|f| theme.color(f, muted_fg))
                        .unwrap_or_else(|| theme.color("magit-branch", muted_fg));
                    let git_color = base.opacity(if dark { 0.76 } else { 0.82 });
                    div()
                        .id(item_id)
                        .flex_none()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(3.5))
                        .text_size(px(11.))
                        .tooltip(pane_text_tooltip(SharedString::from(format!(
                            "Git branch: {branch}"
                        ))))
                        .tooltip_show_delay(PANE_ICON_TOOLTIP_DELAY)
                        .child(
                            gpui::svg()
                                .path("icons/git-branch.svg")
                                .size(px(11.))
                                .text_color(git_color.opacity(0.85)),
                        )
                        .child(
                            div()
                                .max_w(px(*max_width_px))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_color(git_color)
                                .child(branch.clone()),
                        )
                        .into_any_element()
                }
                modeline::HeaderItemKind::LspReady { servers } => {
                    let lsp_dot = theme.color("evil-insert", muted_fg).opacity(if dark {
                        0.75
                    } else {
                        0.80
                    });
                    div()
                        .id(item_id)
                        .flex_none()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.))
                        .text_size(px(10.5))
                        .text_color(muted_fg)
                        .tooltip(pane_text_tooltip(SharedString::from(format!(
                            "LSP ready: {servers}"
                        ))))
                        .tooltip_show_delay(PANE_ICON_TOOLTIP_DELAY)
                        .child(div().size(px(5.)).rounded_full().bg(lsp_dot))
                        .child("LSP")
                        .into_any_element()
                }
                modeline::HeaderItemKind::Text {
                    text,
                    face,
                    max_width_px,
                    tooltip,
                    muted,
                } => {
                    let text_color = match (face.as_deref(), *muted) {
                        (Some(f), true) => {
                            theme
                                .color(f, muted_fg)
                                .opacity(if dark { 0.78 } else { 0.84 })
                        }
                        (Some(f), false) => theme.color(f, title_fg),
                        (None, true) => muted_fg,
                        (None, false) => title_fg,
                    };
                    let bold = face.as_deref().is_some_and(|f| theme.is_bold(f));
                    let mut el = div()
                        .id(item_id)
                        .flex_none()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(11.))
                        .text_color(text_color)
                        .when(bold, |d| d.font_weight(gpui::FontWeight::SEMIBOLD))
                        .child(text.clone());
                    if let Some(w) = max_width_px {
                        el = el.max_w(px(*w));
                    }
                    if let Some(tip) = tooltip {
                        el = el
                            .tooltip(pane_text_tooltip(tip.clone()))
                            .tooltip_show_delay(PANE_ICON_TOOLTIP_DELAY);
                    }
                    el.into_any_element()
                }
            }
        };

        let is_dragging_this = self
            .pane_drag
            .as_ref()
            .is_some_and(|d| d.source_pane == pane_id);
        let is_active_drag_this = self
            .pane_drag
            .as_ref()
            .is_some_and(|d| d.active && d.source_pane == pane_id);
        let show_move_pill = is_dragging_this
            || (self.pane_drag.is_none() && self.hovered_pane_title == Some(pane_id));
        let pill_bg = foreground.opacity(if dark { 0.13 } else { 0.08 });
        let pill_border = foreground.opacity(if dark { 0.09 } else { 0.10 });
        let move_icon_fg = foreground.opacity(0.88);
        let can_drag_move = pane_count > 1 && !is_zoomed && self.pane_drag.is_none();

        let icon_slot = div()
            .id(("pane-move-icon", pane_id))
            .size(px(22.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .when(can_drag_move, |d| {
                d.tooltip(pane_icon_tooltip("Drag to Move"))
                    .tooltip_show_delay(PANE_ICON_TOOLTIP_DELAY)
            })
            .child(if show_move_pill {
                gpui::svg()
                    .path("icons/move.svg")
                    .size(px(15.))
                    .text_color(move_icon_fg)
                    .into_any_element()
            } else {
                crate::tab_icons::render_tab_icon(pane_icon, 22., pane_dimmed)
            });

        let mut title_pill = div()
            .id(("pane-title-drag", pane_id))
            .rounded(px(7.))
            .rounded_smoothing_ios()
            .border_1()
            .border_color(if show_move_pill {
                pill_border
            } else {
                gpui::transparent_black()
            })
            .flex()
            .flex_row()
            .items_center()
            .cursor(if is_active_drag_this {
                CursorStyle::ClosedHand
            } else {
                CursorStyle::OpenHand
            })
            .on_hover(cx.listener(move |this, &hovered, _window, cx| {
                let next = if hovered {
                    Some(pane_id)
                } else if this.hovered_pane_title == Some(pane_id) {
                    None
                } else {
                    return;
                };
                if this.hovered_pane_title != next {
                    this.hovered_pane_title = next;
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &gpui::MouseDownEvent, _window, cx| {
                    this.select_pane(pane_id, cx);
                    this.pane_drag = Some(PaneDrag {
                        source_pane: pane_id,
                        origin: ev.position,
                        cursor: ev.position,
                        active: false,
                        target: None,
                    });
                    cx.notify();
                    cx.stop_propagation();
                }),
            )
            .child(icon_slot);

        if minimal_header {
            title_pill = title_pill
                .flex_none()
                .size(px(24.))
                .ml(px(2.))
                .justify_center();
        } else {
            let mut identity_row = div()
                .flex_initial()
                .min_w_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .overflow_hidden();

            for (idx, item) in header_layout.left.iter().enumerate() {
                identity_row = identity_row.child(render_header_item("l", idx, item));
            }

            title_pill = title_pill
                .flex_initial()
                .min_w_0()
                .max_w_full()
                .h(px(24.))
                .pl(px(2.))
                .pr(px(8.))
                .gap(px(5.))
                .child(identity_row);
        }
        if show_move_pill {
            title_pill = title_pill.bg(pill_bg);
        }

        let left_group = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_row()
            .items_center()
            .child(title_pill);

        // Right-side Scheme-ordered contextual metadata.
        let mut meta_items: Vec<gpui::AnyElement> = Vec::new();
        if !minimal_header {
            for (idx, item) in header_layout.right.iter().enumerate() {
                meta_items.push(render_header_item("r", idx, item));
            }
        }

        let settings = cx.global::<crate::settings::Settings>();
        let glass = settings.liquid_glass();
        let buffer_bevel = settings.buffer_bevel();
        let is_any_dragging = self.pane_drag.as_ref().is_some_and(|d| d.active);

        let mut header = div()
            .id(("pane-header", pane_id))
            .h(px(crate::glass::PANE_HEADER_HEIGHT))
            .w_full()
            .flex_none()
            .pl(px(6.))
            .pr(px(10.))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .cursor(if is_any_dragging {
                CursorStyle::ClosedHand
            } else {
                CursorStyle::Arrow
            })
            .on_hover(cx.listener(move |this, &hovered, _window, cx| {
                let next = if hovered {
                    Some(pane_id)
                } else if this.hovered_pane_header == Some(pane_id) {
                    None
                } else {
                    return;
                };
                if this.hovered_pane_header != next {
                    this.hovered_pane_header = next;
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _ev, _window, cx| {
                    this.select_pane(pane_id, cx);
                    cx.stop_propagation();
                }),
            );
        if glass {
            // Match `beveled_card`'s inner 9px squircle top corners because
            // GPUI's `overflow_hidden()` clips to a rectangle rather than the
            // parent's rounded corners.
            let top_r = if buffer_bevel { px(9.) } else { px(0.) };
            let noise_corners = gpui::Corners {
                top_left: top_r,
                top_right: top_r,
                bottom_right: px(0.),
                bottom_left: px(0.),
            };
            let header_base_bg = if self.pane_terminal_id(pane_id).is_some() {
                theme.color("terminal-background", theme.background())
            } else {
                theme.background()
            };
            header = header
                .occlude()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .backdrop_blur(crate::glass::HEADER_BLUR)
                .bg(crate::glass::pane_header_fill(header_base_bg, true))
                .border_b_1()
                .border_color(crate::glass::pane_header_border(dark))
                .child(crate::glass::noise_overlay_corners(dark, noise_corners));
            if buffer_bevel {
                header = header.rounded_t(top_r).rounded_smoothing_ios();
            }
        }
        header = header.child(left_group);

        let icon_fg = foreground.opacity(if is_selected || is_header_hovered {
            0.55
        } else {
            0.35
        });
        let icon_hover_fg = foreground.opacity(0.95);
        let icon_hover_bg = foreground.opacity(if dark { 0.10 } else { 0.08 });
        let active_btn_bg = foreground.opacity(if dark { 0.14 } else { 0.10 });

        let icon_btn =
            |id_tag: &'static str,
             icon: &'static str,
             tooltip_label: &'static str,
             color: gpui::Hsla,
             active: bool,
             enabled: bool,
             action: fn(&mut Editor, usize, &mut Context<Editor>)| {
                let group: SharedString = format!("pane-hdr-{pane_id}-{id_tag}").into();
                let mut svg = gpui::svg().path(icon).size(px(13.)).text_color(color);
                if enabled {
                    svg = svg.group_hover(group.clone(), move |s| s.text_color(icon_hover_fg));
                }
                let mut btn = div()
                    .id((id_tag, pane_id))
                    .group(group)
                    .size(px(22.))
                    .rounded(px(5.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor(if enabled {
                        CursorStyle::PointingHand
                    } else {
                        CursorStyle::Arrow
                    })
                    .tooltip(pane_icon_tooltip(tooltip_label))
                    .tooltip_show_delay(PANE_ICON_TOOLTIP_DELAY)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _ev, _window, cx| {
                            action(this, pane_id, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .child(svg);
                if enabled {
                    btn = btn.hover(move |s| s.bg(icon_hover_bg));
                }
                if active {
                    btn = btn.bg(active_btn_bg);
                }
                btn
            };

        let mut actions = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(2.));
        if !minimal_header {
            let can_zoom = pane_count > 1 || is_zoomed;
            let zoom_fg = if is_zoomed {
                icon_hover_fg
            } else if can_zoom {
                icon_fg
            } else {
                foreground.opacity(0.22)
            };
            let show_grid_toggle =
                self.pane_terminal_id(pane_id).is_none() && self.doc_supports_grid_toggle(pane_doc);
            let is_grid_active = pane_doc.grid.is_some();
            let show_prose_toggle = self.pane_terminal_id(pane_id).is_none()
                && !show_grid_toggle
                && self.doc_supports_prose_toggle(pane_doc);
            let is_prose_active = pane_doc.prose.is_some();

            let split_menu_target = if self.new_buffer_menu.open {
                match self.new_buffer_menu.target {
                    NewBufferMenuTarget::SplitPane {
                        pane_id: target_pane,
                        axis: target_axis,
                        ..
                    } if target_pane == pane_id => Some(target_axis),
                    _ => None,
                }
            } else {
                None
            };

            // Reclaim horizontal room in unfocused or narrow split headers by
            // showing secondary split/zoom controls on header hover while
            // keeping zoom + close accessible on focused narrow splits.
            let show_split_buttons = is_header_hovered
                || split_menu_target.is_some()
                || (is_selected && tier >= modeline::HeaderWidthTier::Medium);
            let show_zoom_button = is_header_hovered || is_selected || is_zoomed;
            let show_grid_button =
                show_grid_toggle && (is_header_hovered || is_selected || is_grid_active);
            let show_prose_button =
                show_prose_toggle && (is_header_hovered || is_selected || is_prose_active);

            let split_btn = |id_tag: &'static str,
                             icon: &'static str,
                             tooltip_label: &'static str,
                             axis: SplitAxis| {
                let is_menu_active = split_menu_target == Some(axis);
                let color = if is_menu_active {
                    icon_hover_fg
                } else {
                    icon_fg
                };
                let group: SharedString = format!("pane-hdr-{pane_id}-{id_tag}").into();
                let svg = gpui::svg()
                    .path(icon)
                    .size(px(13.))
                    .text_color(color)
                    .group_hover(group.clone(), move |s| s.text_color(icon_hover_fg));
                let bounds_tracker = {
                    let bounds_map = self.split_button_bounds.clone();
                    gpui::canvas(
                        move |bounds, _window, _cx| {
                            bounds_map.borrow_mut().insert((pane_id, axis), bounds);
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0()
                };
                let mut btn = div()
                    .id((id_tag, pane_id))
                    .group(group)
                    .relative()
                    .size(px(22.))
                    .rounded(px(5.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor(CursorStyle::PointingHand)
                    .tooltip(pane_icon_tooltip(tooltip_label))
                    .tooltip_show_delay(PANE_ICON_TOOLTIP_DELAY)
                    .hover(move |s| s.bg(icon_hover_bg))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &gpui::MouseDownEvent, _window, cx| {
                            if this.new_buffer_menu_is_open() {
                                this.cancel_split_button_hold();
                                this.new_buffer_menu_close(cx);
                                cx.stop_propagation();
                                return;
                            }
                            this.titlebar_dropdown_close(cx);
                            this.split_hold_seq = this.split_hold_seq.wrapping_add(1);
                            let seq = this.split_hold_seq;
                            this.split_hold_pending = Some((pane_id, axis));
                            let fallback_pos = ev.position;
                            let timer = cx.background_executor().timer(NEW_BUFFER_MENU_HOLD_DELAY);
                            cx.spawn(async move |ed, cx| {
                                timer.await;
                                let _ = ed.update(cx, |this, cx| {
                                    if this.split_hold_pending == Some((pane_id, axis))
                                        && this.split_hold_seq == seq
                                    {
                                        this.split_hold_pending = None;
                                        let anchor = this
                                            .split_button_bounds
                                            .borrow()
                                            .get(&(pane_id, axis))
                                            .copied()
                                            .unwrap_or_else(|| {
                                                Bounds::new(
                                                    fallback_pos,
                                                    gpui::size(px(0.), px(0.)),
                                                )
                                            });
                                        this.new_buffer_menu_open_for_split(
                                            pane_id, axis, anchor, true, cx,
                                        );
                                    }
                                });
                            })
                            .detach();
                            cx.stop_propagation();
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(move |this, _ev, _window, cx| {
                            if this.split_hold_pending == Some((pane_id, axis)) {
                                this.cancel_split_button_hold();
                                this.pane_header_split(pane_id, axis, cx);
                            } else if this.new_buffer_menu_opened_by_hold() {
                                // Released directly on the split button after
                                // the hold menu opened: keep the menu open for
                                // clicking or keyboard selection.
                                this.clear_new_buffer_menu_opened_by_hold();
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &gpui::MouseDownEvent, _window, cx| {
                            this.cancel_split_button_hold();
                            if matches!(
                                this.new_buffer_menu.target,
                                NewBufferMenuTarget::SplitPane {
                                    pane_id: pid,
                                    axis: a,
                                    ..
                                } if this.new_buffer_menu.open && pid == pane_id && a == axis
                            ) {
                                this.new_buffer_menu_close(cx);
                            } else {
                                let anchor = this
                                    .split_button_bounds
                                    .borrow()
                                    .get(&(pane_id, axis))
                                    .copied()
                                    .unwrap_or_else(|| {
                                        Bounds::new(ev.position, gpui::size(px(0.), px(0.)))
                                    });
                                this.new_buffer_menu_open_for_split(
                                    pane_id, axis, anchor, false, cx,
                                );
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .child(bounds_tracker)
                    .child(svg);
                if is_menu_active {
                    btn = btn.bg(active_btn_bg);
                }
                btn
            };

            if show_grid_button {
                actions = actions.child(icon_btn(
                    "pane-grid-toggle",
                    "icons/grid.svg",
                    if is_grid_active {
                        "View as Text"
                    } else {
                        "View as Grid"
                    },
                    if is_grid_active {
                        icon_hover_fg
                    } else {
                        icon_fg
                    },
                    is_grid_active,
                    true,
                    Self::pane_header_toggle_grid,
                ));
            }
            if show_prose_button {
                actions = actions.child(icon_btn(
                    "pane-prose-toggle",
                    "icons/file-text.svg",
                    if is_prose_active {
                        "View as Raw Markdown"
                    } else {
                        "View in Writer"
                    },
                    if is_prose_active {
                        icon_hover_fg
                    } else {
                        icon_fg
                    },
                    is_prose_active,
                    true,
                    Self::pane_header_toggle_prose,
                ));
            }
            if show_split_buttons {
                actions = actions
                    .child(split_btn(
                        "pane-split-right",
                        "icons/split-right.svg",
                        "Split Right",
                        SplitAxis::Horizontal,
                    ))
                    .child(split_btn(
                        "pane-split-down",
                        "icons/split-down.svg",
                        "Split Down",
                        SplitAxis::Vertical,
                    ));
            }
            if show_zoom_button {
                actions = actions.child(icon_btn(
                    "pane-zoom",
                    if is_zoomed {
                        "icons/minimize-2.svg"
                    } else {
                        "icons/maximize-2.svg"
                    },
                    if is_zoomed { "Unzoom" } else { "Zoom" },
                    zoom_fg,
                    is_zoomed,
                    can_zoom,
                    Self::pane_header_toggle_zoom,
                ));
            }
        }
        actions = actions.child(icon_btn(
            "pane-close",
            "icons/x.svg",
            "Close",
            icon_fg,
            false,
            true,
            Self::pane_header_close,
        ));

        let mut right_group = div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.));
        if !meta_items.is_empty() {
            let mut meta_row = div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.));
            for item in meta_items {
                meta_row = meta_row.child(item);
            }
            right_group = right_group
                .child(meta_row)
                .child(div().flex_none().w(px(1.)).h(px(12.)).bg(subtle_sep_fg));
        }
        right_group = right_group.child(actions);

        header = header.child(right_group);

        header.into_any_element()
    }

    /// Floating ghost pill following the cursor while dragging a buffer title
    /// to move/split it onto another pane.
    pub(super) fn render_pane_drag_ghost(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let drag = self.pane_drag.as_ref().filter(|d| d.active)?;
        let theme = cx.global::<Theme>();
        let foreground = theme.foreground();
        let pill_bg = theme.title_bar_pill_bg();
        let pill_border = theme.title_bar_pill_border();
        let dark = pill_bg.lightness < 0.5;
        let doc = self.pane_doc(drag.source_pane);
        let icon = self.pane_tab_icon(drag.source_pane);
        let label: SharedString = doc.name.clone().into();
        let glass = cx.global::<crate::settings::Settings>().liquid_glass();
        let ghost_body = div()
            .h(px(30.))
            .pl(px(5.))
            .pr(px(12.))
            .max_w(px(220.))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(7.))
            .text_size(px(12.))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(foreground)
            .child(crate::tab_icons::render_tab_icon(icon, 20., false))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(label),
            );
        let ghost = if glass {
            crate::glass::floating_glass_panel(ghost_body, pill_bg, px(8.), dark)
        } else {
            let shadow = gpui::BoxShadow::new(
                px(0.),
                px(6.),
                gpui::black().opacity(if dark { 0.45 } else { 0.22 }),
            )
            .blur_radius(px(16.));
            ghost_body
                .rounded(px(8.))
                .rounded_smoothing_ios()
                .bg(pill_bg.opacity(0.95))
                .border_1()
                .border_color(pill_border)
                .shadow(vec![shadow])
        };

        Some(
            gpui::deferred(
                gpui::anchored()
                    .position(drag.cursor)
                    .offset(point(px(14.), px(10.)))
                    .snap_to_window()
                    .child(ghost),
            )
            .priority(10)
            .into_any_element(),
        )
    }

    /// Render the active tab group's layout — either the single zoomed pane
    /// filling the full frame or the full split-pane tree.
    pub(super) fn render_active_layout(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        if let Some(zoomed) = self.zoomed_pane() {
            let leaf = WindowLayout::Leaf(zoomed);
            self.render_layout(&leaf, &[], cx)
        } else {
            self.render_layout(&self.layout, &[], cx)
        }
    }

    /// Recursively render the split layout into nested flex containers. `path`
    /// (a/b descents from the root) identifies each split so its gap can start
    /// a resize drag. Each leaf pane renders as its own rounded, beveled buffer
    /// card over the outer chrome so vertical and horizontal splits appear as
    /// independent buffers rather than separated by a line.
    pub(super) fn render_layout(
        &self,
        layout: &WindowLayout,
        path: &[Child],
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = cx.global::<Theme>();
        let background = theme.background();
        let terminal_background = theme.color("terminal-background", background);
        let title_bar_bg = theme.title_bar_bg();
        let bevel_outer = theme.buffer_bevel_outer();
        let bevel_inner = theme.buffer_bevel_inner();
        let divider_color = theme.color("window-divider", bevel_outer);
        let drop_bg = theme.pane_drop_bg();
        let drop_border = theme.pane_drop_border();
        let settings = cx.global::<crate::settings::Settings>();
        let show_header = settings.buffer_header();
        let buffer_bevel = settings.buffer_bevel();
        let glass = settings.liquid_glass();
        let split_gap = if buffer_bevel {
            px(6.).max(px(settings.divider_width()))
        } else {
            px(settings.divider_width())
        };
        let pane_count = self.layout.leaves().len();
        match layout {
            WindowLayout::Leaf(id) => {
                // A terminal pane draws the grid via `TerminalElement`; everything
                // else uses the text `EditorElement`.
                let content = if self.pane_grid(*id).is_some() {
                    super::grid_element::GridElement {
                        editor: cx.entity(),
                        pane: *id,
                    }
                    .into_any_element()
                } else if self.pane_hex(*id).is_some() {
                    super::hexbuf_element::HexElement {
                        editor: cx.entity(),
                        pane: *id,
                    }
                    .into_any_element()
                } else if self.pane_prose(*id).is_some() {
                    super::prose_element::ProseElement {
                        editor: cx.entity(),
                        pane: *id,
                    }
                    .into_any_element()
                } else if let Some(tid) = self.pane_terminal_id(*id) {
                    crate::element::TerminalElement {
                        editor: cx.entity(),
                        pane: *id,
                        id: tid,
                    }
                    .into_any_element()
                } else {
                    EditorElement {
                        editor: cx.entity(),
                        pane: *id,
                    }
                    .into_any_element()
                };
                let is_any_dragging = self.pane_drag.as_ref().is_some_and(|d| d.active);
                let overlay_header = glass && show_header;
                // `C-x C-+` scales this pane's buffer text (Emacs text-scale).
                // When Liquid Glass overlays the frosted pane header, reserve
                // `PANE_HEADER_BLEED` (`34px` header + `6px` gap) at the top so
                // line 1 starts at the exact same position while scrolled lines
                // flow upward behind the blurred header.
                let cell = div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .px(px(8.))
                    .pt(px(if overlay_header {
                        crate::glass::PANE_HEADER_BLEED
                    } else if show_header {
                        6.
                    } else {
                        8.
                    }))
                    .pb(px(8.))
                    .cursor(if is_any_dragging {
                        CursorStyle::ClosedHand
                    } else {
                        CursorStyle::IBeam
                    });
                let cell = match self.buffer_text_style(&self.pane_doc(*id).name, cx) {
                    Some((size, height)) => cell.text_size(px(size)).line_height(px(height)),
                    None => cell,
                };
                let selected = self.pane_is_selected(*id);
                let dark = title_bar_bg.lightness < 0.5;
                let is_drag_source = self
                    .pane_drag
                    .as_ref()
                    .is_some_and(|d| d.active && d.source_pane == *id);
                let drop_zone = self.pane_drag.as_ref().and_then(|d| {
                    if d.active {
                        d.target.filter(|&(t, _)| t == *id).map(|(_, z)| z)
                    } else {
                        None
                    }
                });
                // Dim unfocused split panes slightly so focus reads at a glance,
                // and dim the dragged source pane further while it is picked up.
                let mut body = div().relative().flex_1().min_h_0().flex().flex_col();
                if overlay_header {
                    // Paint buffer content first so the overlaid frosted pane
                    // header's `backdrop_blur` samples scrolled lines behind it.
                    body = body
                        .child(cell.child(content))
                        .child(self.render_pane_header(*id, pane_count, cx));
                } else {
                    if show_header {
                        body = body.child(self.render_pane_header(*id, pane_count, cx));
                    }
                    body = body.child(cell.child(content));
                }
                if is_drag_source {
                    body = body.opacity(0.42);
                } else if pane_count > 1 && !selected {
                    body = body.opacity(0.68);
                }
                let pane_base_bg = if self.pane_terminal_id(*id).is_some() {
                    terminal_background
                } else {
                    background
                };
                let card_bg = crate::glass::buffer_card_bg(pane_base_bg, glass);
                let card = if !buffer_bevel {
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .bg(card_bg)
                        .overflow_hidden()
                        .child(body)
                } else {
                    crate::glass::beveled_card(
                        body,
                        card_bg,
                        bevel_outer,
                        bevel_inner,
                        dark,
                        selected && self.blink.window_active,
                        glass,
                    )
                    .size_full()
                };
                // Record the full card bounds (including header) during paint
                // so dragging a buffer over any part of this card finds it.
                let bounds_map = self.pane_card_bounds.clone();
                let pane_id = *id;
                let bounds_tracker = gpui::canvas(
                    move |bounds, _window, _cx| {
                        bounds_map.borrow_mut().insert(pane_id, bounds);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0();
                let mut wrapper = div()
                    .relative()
                    .size_full()
                    .child(bounds_tracker)
                    .child(card);
                if let Some(zone) = drop_zone {
                    let mut highlight = div()
                        .absolute()
                        .bg(drop_bg)
                        .border_2()
                        .border_color(drop_border)
                        .rounded(px(8.));
                    if glass {
                        highlight = highlight
                            .backdrop_blur(crate::glass::DROP_ZONE_BLUR)
                            .rounded_smoothing_ios();
                    }
                    highlight = match zone {
                        DropZone::Left => highlight
                            .top(px(4.))
                            .bottom(px(4.))
                            .left(px(4.))
                            .right(gpui::relative(0.5)),
                        DropZone::Right => highlight
                            .top(px(4.))
                            .bottom(px(4.))
                            .left(gpui::relative(0.5))
                            .right(px(4.)),
                        DropZone::Top => highlight
                            .top(px(4.))
                            .bottom(gpui::relative(0.5))
                            .left(px(4.))
                            .right(px(4.)),
                        DropZone::Bottom => highlight
                            .top(gpui::relative(0.5))
                            .bottom(px(4.))
                            .left(px(4.))
                            .right(px(4.)),
                    };
                    wrapper = wrapper.child(highlight);
                }
                wrapper.into_any_element()
            }
            WindowLayout::Split {
                axis, ratio, a, b, ..
            } => {
                let axis = *axis;
                let vertical = axis == SplitAxis::Vertical;
                let a = self.render_layout(a, &[path, &[Child::A]].concat(), cx);
                let b = self.render_layout(b, &[path, &[Child::B]].concat(), cx);
                // Transparent chrome gap between independent buffer cards that
                // still serves as the draggable resize handle for this split.
                let drag_path = path.to_vec();
                let divider_gap = {
                    let bar = if vertical {
                        div()
                            .flex_none()
                            .h(split_gap)
                            .w_full()
                            .cursor(CursorStyle::ResizeUpDown)
                    } else {
                        div()
                            .flex_none()
                            .w(split_gap)
                            .h_full()
                            .cursor(CursorStyle::ResizeLeftRight)
                    };
                    let bar = if buffer_bevel {
                        bar
                    } else {
                        bar.bg(divider_color)
                    };
                    bar.on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, ev: &gpui::MouseDownEvent, _window, cx| {
                            if ev.click_count >= 2 {
                                this.resizing = None;
                                this.reset_split_ratio(&drag_path, cx);
                            } else {
                                this.resizing = Some(ResizeDrag {
                                    path: drag_path.clone(),
                                    axis,
                                });
                            }
                            cx.stop_propagation();
                        }),
                    )
                };
                let container = if vertical {
                    div().flex().flex_col()
                } else {
                    div().flex().flex_row()
                };
                // Split the space remaining after `split_gap` proportionally by
                // `ratio` so a 50/50 split produces identical card sizes.
                let slot = |weight: f32, child: gpui::AnyElement| {
                    let s = div()
                        .flex_grow(weight.max(0.0))
                        .flex_shrink(1.)
                        .flex_basis(px(0.))
                        .min_w(px(0.))
                        .min_h(px(0.))
                        .flex()
                        .flex_col();
                    if vertical { s.w_full() } else { s.h_full() }.child(child)
                };
                container
                    .size_full()
                    .child(slot(*ratio, a))
                    .child(divider_gap)
                    .child(slot(1.0 - *ratio, b))
                    .into_any_element()
            }
        }
    }

    /// Handle a non-text key (Enter/Tab/Backspace/Delete) in a special buffer:
    /// resolve it against the buffer's keymap and run any binding. Returns
    /// whether the active buffer is special (so callers skip the edit fallback).
    pub(super) fn special_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if self.active.special.is_none() {
            return false;
        }
        // Escape ends a keyboard selection before the buffer sees it.
        if self.special_selecting() && key == "escape" {
            self.special_select_end(cx);
            return true;
        }
        if let Some(expr) = self
            .keymap
            .resolve(&self.active.modes, key)
            .map(str::to_string)
        {
            self.run_script(&expr, cx);
        }
        true // read-only: the key is consumed whether or not it was bound
    }

    /// In a NORMAL (editable) buffer, let an active mode rebind a special key
    /// (Enter/Tab) — Emacs's major modes do this (comint RET, etc.). Returns
    /// whether a binding ran; if not, the caller does the default edit.
    pub(super) fn mode_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        match self
            .keymap
            .resolve(&self.active.modes, key)
            .map(str::to_string)
        {
            Some(expr) => {
                self.run_script(&expr, cx);
                true
            }
            None => false,
        }
    }

    /// Let the active modal keymap claim an OS-special key (Tab, Enter, the
    /// arrows, Home/End, Backspace, Delete).
    ///
    /// Those keys are bound as gpui actions, which dispatch BEFORE the raw
    /// key-down listener, so they never reach [`Editor::on_key_down`] and never
    /// reach the evil/helix keymaps. Without this hook `(define-key
    /// "evil-normal" "tab" …)` is silently dead: it resolves against a keymap
    /// nothing consults. Called first from each `act_*` handler, so a modal
    /// binding wins over the built-in behaviour; unbound falls through
    /// untouched, which keeps every default intact.
    ///
    /// Only consulted while the modal layer is intercepting, so this is inert
    /// under plain Emacs keys.
    pub(super) fn modal_action_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if !self.evil_intercepts() || self.active.special.is_some() {
            return false;
        }
        let state = self.evil_keymap();
        match self
            .keymap
            .resolve_evil(state, &self.active.modes, key)
            .map(str::to_string)
        {
            Some(expr) => {
                self.dispatch_recorded(&expr, cx);
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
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
        assert!(
            matches!(sidebar, WindowLayout::Split { ratio, .. } if (ratio - 0.22).abs() < 1e-6)
        );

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
    fn pane_history_tracks_renames_and_kill_buffer_prefers_pane_history(
        cx: &mut gpui::TestAppContext,
    ) {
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
    fn switching_to_buffer_in_other_tab_group_shifts_instead_of_moving(
        cx: &mut gpui::TestAppContext,
    ) {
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
    fn winner_history_and_session_restore_are_isolated_per_tab_group(
        cx: &mut gpui::TestAppContext,
    ) {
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
    fn dired_file_tree_pane_header_renders_icon_and_close_button_only(
        cx: &mut gpui::TestAppContext,
    ) {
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
                (f32::from(restored_left.size.width) - f32::from(initial_left.size.width)).abs()
                    < 2.0
            );
            assert!(
                (f32::from(restored_right.size.width) - f32::from(initial_right.size.width)).abs()
                    < 2.0
            );
        });
    }

    #[gpui::test]
    fn pane_zoom_is_scoped_per_tab_group_and_clears_on_layout_changes(
        cx: &mut gpui::TestAppContext,
    ) {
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
}
