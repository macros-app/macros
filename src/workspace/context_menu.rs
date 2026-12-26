//! Floating right-click context menu rendering for [`Workspace`].

use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, MouseButton, ParentElement, Styled, div,
    px,
};

use crate::editor::{ContextMenuDot, ContextMenuRow, ContextMenuView};
use crate::theme::rgb;

use super::*;

/// Estimated width (px) used for clamping the floating menu inside the viewport.
const CONTEXT_MENU_EST_WIDTH: f32 = 270.0;
const CONTEXT_MENU_MIN_WIDTH: f32 = 210.0;
const CONTEXT_MENU_MAX_WIDTH: f32 = 360.0;
const CONTEXT_MENU_ACTION_HEIGHT: f32 = 24.0;
const CONTEXT_MENU_HEADING_HEIGHT: f32 = 22.0;
const CONTEXT_MENU_HINT_HEIGHT: f32 = 22.0;
const CONTEXT_MENU_SEP_HEIGHT: f32 = 7.0;
const CONTEXT_MENU_MARGIN: f32 = 8.0;

/// Compute the top-left `(x, y)` in window coordinates for a context menu
/// anchored at `anchor` inside a viewport of `(vw, vh)` so it stays on screen.
pub(super) fn clamp_context_menu_origin(
    anchor_x: f32,
    anchor_y: f32,
    est_w: f32,
    est_h: f32,
    vw: f32,
    vh: f32,
) -> (f32, f32) {
    let x = if anchor_x + est_w > vw - CONTEXT_MENU_MARGIN {
        (vw - est_w - CONTEXT_MENU_MARGIN).max(CONTEXT_MENU_MARGIN)
    } else {
        anchor_x.max(CONTEXT_MENU_MARGIN)
    };
    let y = if anchor_y + est_h > vh - CONTEXT_MENU_MARGIN {
        let flipped = anchor_y - est_h;
        if flipped >= CONTEXT_MENU_MARGIN {
            flipped
        } else {
            (vh - est_h - CONTEXT_MENU_MARGIN).max(CONTEXT_MENU_MARGIN)
        }
    } else {
        anchor_y.max(CONTEXT_MENU_MARGIN)
    };
    (x, y)
}

fn estimate_menu_height(rows: &[ContextMenuRow]) -> f32 {
    let inner: f32 = rows
        .iter()
        .map(|row| match row {
            ContextMenuRow::Heading { .. } => CONTEXT_MENU_HEADING_HEIGHT,
            ContextMenuRow::Separator => CONTEXT_MENU_SEP_HEIGHT,
            ContextMenuRow::Hint(_) => CONTEXT_MENU_HINT_HEIGHT,
            ContextMenuRow::Action { .. } => CONTEXT_MENU_ACTION_HEIGHT,
        })
        .sum();
    inner + 12.0
}

impl Workspace {
    /// Transparent full-window backdrop behind an open right-click context
    /// menu. Left-click or scroll dismisses it; right-click immediately opens a
    /// fresh context menu at the newly clicked location.
    pub(super) fn render_context_menu_backdrop(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .occlude()
            .absolute()
            .inset_0()
            .on_scroll_wheel(cx.listener(|this, _ev, _window, cx| {
                this.editor
                    .update(cx, |editor, cx| editor.context_menu_close(cx));
                cx.stop_propagation();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _ev, _window, cx| {
                    this.editor
                        .update(cx, |editor, cx| editor.context_menu_close(cx));
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, ev, window, cx| {
                    this.editor
                        .update(cx, |editor, cx| editor.on_right_mouse_down(ev, window, cx));
                    cx.stop_propagation();
                }),
            )
            .into_any_element()
    }

    /// Floating context menu anchored at the right-clicked location, deferred
    /// above the editor and the backdrop.
    pub(super) fn render_context_menu(
        &self,
        menu: &ContextMenuView,
        viewport: gpui::Size<gpui::Pixels>,
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.global::<Theme>();
        let fg = theme.foreground();
        let mut hairline = colors.dim;
        hairline.alpha *= 0.4;
        let mut hover_bg = colors.dim;
        hover_bg.alpha = 0.16;

        let dot_error = theme.color("diagnostic-error", rgb(0xf14c4c));
        let dot_warning = theme.color("diagnostic-warning", rgb(0xcca700));
        let dot_info = theme.color("diagnostic-info", rgb(0x3794ff));
        let dot_hint = theme.color("diagnostic-hint", dot_info);

        let glass = cx.global::<crate::settings::Settings>().liquid_glass();
        let dark = crate::glass::is_dark(colors.mode_line_bg);

        let mut panel = div()
            .flex()
            .flex_col()
            .py_1()
            .min_w(px(CONTEXT_MENU_MIN_WIDTH))
            .max_w(px(CONTEXT_MENU_MAX_WIDTH))
            .whitespace_nowrap()
            .overflow_hidden()
            .text_size(px(12.))
            .text_color(fg)
            .on_scroll_wheel(|_ev, _window, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Left, |_ev, _window, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_ev, _window, cx| cx.stop_propagation());

        if glass {
            panel = panel
                .backdrop_blur(crate::glass::OVERLAY_BLUR)
                .bg(crate::glass::floating_fill(colors.mode_line_bg, true))
                .border_1()
                .border_color(crate::glass::floating_border(dark, hairline, true))
                .rounded(px(11.))
                .rounded_smoothing_ios()
                .shadow(crate::glass::floating_shadows(dark));
        } else {
            panel = panel
                .bg(colors.mode_line_bg)
                .border_1()
                .border_color(hairline)
                .rounded_lg()
                .shadow_md();
        }

        for (row_idx, row) in menu.rows.iter().enumerate() {
            match row {
                ContextMenuRow::Separator => {
                    panel = panel.child(div().my(px(3.)).mx(px(6.)).h(px(1.)).bg(hairline));
                }
                ContextMenuRow::Heading { text, dot } => {
                    let mut header = div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .px(px(10.))
                        .h(px(CONTEXT_MENU_HEADING_HEIGHT))
                        .text_size(px(11.))
                        .text_color(colors.dim)
                        .overflow_hidden();
                    if let Some(dot) = dot {
                        let color = match dot {
                            ContextMenuDot::Error => dot_error,
                            ContextMenuDot::Warning => dot_warning,
                            ContextMenuDot::Info => dot_info,
                            ContextMenuDot::Hint => dot_hint,
                        };
                        header =
                            header.child(div().flex_none().size(px(7.)).rounded_full().bg(color));
                    }
                    header = header.child(div().overflow_hidden().child(text.clone()));
                    panel = panel.child(header);
                }
                ContextMenuRow::Hint(text) => {
                    panel = panel.child(
                        div()
                            .flex()
                            .items_center()
                            .px(px(10.))
                            .h(px(CONTEXT_MENU_HINT_HEIGHT))
                            .text_size(px(11.5))
                            .text_color(colors.dim)
                            .child(text.clone()),
                    );
                }
                ContextMenuRow::Action {
                    id,
                    label,
                    shortcut,
                    disabled,
                    primary,
                } => {
                    let action_id = *id;
                    let is_selected = menu.selected == Some(action_id);
                    let mut item = div()
                        .id(("editor-context-menu-item", row_idx))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_4()
                        .mx_1()
                        .px(px(8.))
                        .h(px(CONTEXT_MENU_ACTION_HEIGHT))
                        .rounded_md()
                        .text_color(if *disabled { colors.dim } else { fg });
                    if *primary && !*disabled {
                        item = item.font_weight(gpui::FontWeight::MEDIUM);
                    }
                    if is_selected && !*disabled {
                        item = item.bg(hover_bg);
                    }
                    item = item.child(div().overflow_hidden().child(label.clone()));
                    if let Some(sc) = shortcut {
                        item = item.child(
                            div()
                                .flex_none()
                                .text_size(px(11.))
                                .text_color(colors.dim)
                                .child(sc.clone()),
                        );
                    }
                    if !*disabled {
                        item = item
                            .cursor(gpui::CursorStyle::PointingHand)
                            .hover(move |s| s.bg(hover_bg))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _ev, _window, cx| {
                                    this.editor.update(cx, |editor, cx| {
                                        editor.context_menu_click(action_id, cx);
                                    });
                                    cx.stop_propagation();
                                }),
                            );
                    }
                    panel = panel.child(item);
                }
            }
        }

        let est_h = estimate_menu_height(&menu.rows);
        let (x, y) = clamp_context_menu_origin(
            f32::from(menu.position.x),
            f32::from(menu.position.y),
            CONTEXT_MENU_EST_WIDTH,
            est_h,
            f32::from(viewport.width),
            f32::from(viewport.height),
        );

        gpui::deferred(
            div()
                .occlude()
                .absolute()
                .left(px(x))
                .top(px(y))
                .child(panel),
        )
        .priority(3)
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::clamp_context_menu_origin;

    #[test]
    fn context_menu_clamps_inside_viewport() {
        // Fits comfortably at anchor.
        assert_eq!(
            clamp_context_menu_origin(100.0, 120.0, 260.0, 180.0, 900.0, 640.0),
            (100.0, 120.0)
        );
        // Near right edge: shifts left to stay inside margin.
        assert_eq!(
            clamp_context_menu_origin(800.0, 120.0, 260.0, 180.0, 900.0, 640.0),
            (632.0, 120.0)
        );
        // Near bottom edge: flips upward above the cursor.
        assert_eq!(
            clamp_context_menu_origin(100.0, 580.0, 260.0, 180.0, 900.0, 640.0),
            (100.0, 400.0)
        );
        // Short window where flipping would go off the top: clamps to bottom margin.
        assert_eq!(
            clamp_context_menu_origin(100.0, 100.0, 260.0, 200.0, 900.0, 240.0),
            (100.0, 32.0)
        );
    }
}
