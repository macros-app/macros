//! Workspace title-bar workspace switcher dropdown, per-host buffer pill tabs,
//! backdrop, and menu rendering.

use std::time::Duration;

use gpui::{
    Animation, AnimationExt, Context, InteractiveElement, IntoElement, ParentElement, SharedString,
    Styled, div, point, px,
};

use crate::editor::{
    BUFFER_SWITCHER_GROUP_GAP, BUFFER_SWITCHER_HEADER_HEIGHT, BUFFER_SWITCHER_ROW_HEIGHT,
    BUFFER_SWITCHER_SEARCH_HEIGHT, BufferSwitcherHostStatus, BufferSwitcherView,
    NEW_BUFFER_MENU_HOLD_DELAY, NewBufferMenuRow, NewBufferMenuTarget, NewBufferMenuView,
    TitlebarTab, TitlebarTabTarget,
};

use super::*;

/// Uniform width (px) for the title-bar workspace switcher ("Default") pill and
/// each title-bar buffer/tab-group pill so every tab is the same size and
/// closing a tab slides the next tab's close button directly under the cursor.
const TITLEBAR_TAB_WIDTH: f32 = 216.0;
/// Horizontal gap (px) between adjacent title-bar buffer pill tabs.
const TITLEBAR_TAB_GAP: f32 = 4.0;
/// Horizontal padding (px) at the edges of the title-bar buffer tab strip.
const TITLEBAR_TAB_STRIP_PAD_X: f32 = 2.0;
/// Press-and-hold duration before the title-bar `+` button unfolds the
/// new-buffer dropdown menu instead of immediately creating a default tab.
const NEW_TAB_HOLD_DELAY: Duration = NEW_BUFFER_MENU_HOLD_DELAY;

impl Workspace {
    /// Shared glass capsule Oklab gradient and shadows for title-bar pill controls.
    pub(super) fn titlebar_pill_style(
        theme: &Theme,
    ) -> (gpui::Background, gpui::Hsla, Vec<gpui::BoxShadow>) {
        let pill_bg = theme.title_bar_pill_bg();
        let pill_border = theme.title_bar_pill_border();
        let dark = pill_bg.lightness < 0.5;
        let pill_fill = crate::glass::pill_fill(pill_bg, dark, crate::glass::RimIntensity::Active);
        let shadows = if dark {
            vec![
                gpui::BoxShadow::new(px(0.), px(1.), gpui::black().opacity(0.38))
                    .blur_radius(px(4.)),
                gpui::BoxShadow::new(px(0.), px(0.), gpui::white().opacity(0.14))
                    .blur_radius(px(7.))
                    .inset(),
                gpui::BoxShadow::new(px(0.), px(1.), gpui::white().opacity(0.16))
                    .blur_radius(px(1.))
                    .inset(),
            ]
        } else {
            vec![
                gpui::BoxShadow::new(px(0.), px(1.), gpui::black().opacity(0.09))
                    .blur_radius(px(4.)),
                gpui::BoxShadow::new(px(0.), px(0.), gpui::white().opacity(0.78))
                    .blur_radius(px(6.))
                    .inset(),
                gpui::BoxShadow::new(px(0.), px(1.), gpui::white().opacity(0.92))
                    .blur_radius(px(1.))
                    .inset(),
            ]
        };
        (pill_fill, pill_border, shadows)
    }

    /// Accent dot shown to the left of a buffer or tab group label when
    /// background processing finished while that buffer was unfocused.
    fn render_unread_dot(color: gpui::Hsla) -> impl IntoElement {
        div().flex_none().size(px(6.)).rounded_full().bg(color)
    }

    fn unread_dot_color(theme: &Theme) -> gpui::Hsla {
        theme.color("diagnostic-info", crate::theme::rgb(0x3794ff))
    }

    /// The main title-bar workspace/host switcher pill: layers or network icon,
    /// active tab group / host name ("Default" / remote host alias + optional host
    /// subtitle), and a chevron. Clicking unfolds
    /// [`Self::render_buffer_switcher_menu`].
    pub(super) fn render_buffer_switcher_trigger(
        &self,
        view: &BufferSwitcherView,
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = cx.global::<Theme>();
        let glass = cx.global::<crate::settings::Settings>().liquid_glass();
        let foreground = theme.foreground();
        let resting_fg = foreground.opacity(0.9);
        let icon_color = foreground.opacity(0.75);
        let chevron_color = foreground.opacity(0.65);
        let unread_dot = Self::unread_dot_color(theme);
        let pill_bg = theme.title_bar_pill_bg();
        let dark = pill_bg.lightness < 0.5;
        let (pill_fill, pill_border, shadows) = Self::titlebar_pill_style(theme);
        let hover_fill = crate::glass::pill_fill(pill_bg, dark, crate::glass::RimIntensity::Hover);
        let hover_rim =
            crate::glass::specular_rim_gradient(dark, crate::glass::RimIntensity::Hover);
        let active_rim =
            crate::glass::specular_rim_gradient(dark, crate::glass::RimIntensity::Active);
        let hover_shadows = shadows.clone();

        let icon_path = if view.trigger_remote {
            "icons/network.svg"
        } else {
            "icons/layers.svg"
        };
        let has_subtitle = view.trigger_subtitle.is_some();
        let height = px(if has_subtitle { 34. } else { 32. });
        #[cfg(test)]
        let trigger_bounds_tracker = {
            let bounds_slot = self.switcher_trigger_bounds.clone();
            gpui::canvas(
                move |bounds, _window, _cx| {
                    *bounds_slot.borrow_mut() = Some(bounds);
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
        };
        let label_block = if let Some(subtitle) = &view.trigger_subtitle {
            div()
                .flex_1()
                .flex()
                .flex_col()
                .min_w_0()
                .child(
                    div()
                        .text_size(px(11.5))
                        .line_height(px(13.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(view.trigger_label.clone()),
                )
                .child(
                    div()
                        .text_size(px(9.5))
                        .line_height(px(11.))
                        .text_color(colors.dim)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(subtitle.clone()),
                )
        } else {
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(view.trigger_label.clone())
        };

        let content_row = || {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(7.))
                .pl(px(10.))
                .pr(px(8.))
                .child(
                    gpui::svg()
                        .path(icon_path)
                        .size(px(14.))
                        .flex_none()
                        .text_color(icon_color),
                )
                .when(view.trigger_unread, |d| {
                    d.child(Self::render_unread_dot(unread_dot))
                })
                .child(label_block)
                .child(
                    gpui::svg()
                        .path("icons/chevron-down.svg")
                        .size(px(12.))
                        .flex_none()
                        .text_color(chevron_color),
                )
        };

        if glass {
            let group_name: SharedString = "titlebar-buffer-switcher-group".into();
            let mut inner = content_row()
                .size_full()
                .rounded(px(7.))
                .rounded_smoothing_ios()
                .group_hover(group_name.clone(), move |style| {
                    style.bg(hover_fill).text_color(foreground)
                });
            if view.open {
                inner = inner.bg(pill_fill).text_color(foreground);
            }
            let mut trigger = div()
                .id("titlebar-buffer-switcher-trigger")
                .group(group_name)
                .relative()
                .flex_none()
                .w(px(TITLEBAR_TAB_WIDTH))
                .p(px(1.))
                .h(height)
                .rounded(px(8.))
                .rounded_smoothing_ios()
                .bg(gpui::transparent_black())
                .text_size(px(12.5))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(resting_fg)
                .cursor(gpui::CursorStyle::PointingHand)
                .hover(move |style| style.bg(hover_rim).shadow(hover_shadows.clone()))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _ev, _window, cx| {
                        this.dismiss_app_menu();
                        this.dismiss_tab_hover_popover();
                        this.editor
                            .update(cx, |editor, cx| editor.buffer_switcher_toggle(cx));
                        cx.stop_propagation();
                    }),
                )
                .child(inner);
            #[cfg(test)]
            {
                trigger = trigger.child(trigger_bounds_tracker);
            }
            if view.open {
                trigger = trigger.bg(active_rim).shadow(shadows);
            }
            return trigger;
        }

        let mut trigger = div()
            .id("titlebar-buffer-switcher-trigger")
            .relative()
            .flex_none()
            .w(px(TITLEBAR_TAB_WIDTH))
            .border_1()
            .border_color(gpui::transparent_black())
            .hover(move |style| {
                style
                    .bg(pill_fill)
                    .border_color(pill_border)
                    .shadow(hover_shadows.clone())
                    .text_color(foreground)
            })
            .h(height)
            .rounded(px(8.))
            .rounded_smoothing_ios()
            .text_size(px(12.5))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(resting_fg)
            .cursor(gpui::CursorStyle::PointingHand)
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _ev, _window, cx| {
                    this.dismiss_app_menu();
                    this.dismiss_tab_hover_popover();
                    this.editor
                        .update(cx, |editor, cx| editor.buffer_switcher_toggle(cx));
                    cx.stop_propagation();
                }),
            )
            .child(content_row().size_full());
        #[cfg(test)]
        {
            trigger = trigger.child(trigger_bounds_tracker);
        }
        if view.open {
            trigger = trigger
                .bg(pill_fill)
                .border_color(pill_border)
                .shadow(shadows)
                .text_color(foreground);
        }
        trigger
    }

    /// Horizontally scrollable strip of buffer pill tabs for the currently
    /// active host (either all local buffers, or only the active remote host's
    /// buffers). Sits directly to the right of the main workspace switcher.
    pub(super) fn render_titlebar_buffer_tabs(
        &self,
        tabs: &[TitlebarTab],
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        // Put `.occlude()` on the scrollable strip itself rather than on each
        // child tab pill: a child with `BlockMouse` sits in front of its parent
        // hitbox and blocks GPUI's `should_handle_scroll` on the strip. Because
        // the strip shrinks to fit (`flex_shrink(1.)`, no `flex_grow`), empty
        // title-bar space to the right still falls through to `drag_layer`.
        let mut strip = div()
            .id("titlebar-buffer-tabs")
            .occlude()
            .flex_shrink(1.)
            .min_w_0()
            .h_full()
            .px(px(TITLEBAR_TAB_STRIP_PAD_X))
            .overflow_x_scroll()
            .track_scroll(&self.tabs_scroll_handle)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(TITLEBAR_TAB_GAP));
        for (index, tab) in tabs.iter().enumerate() {
            strip = strip.child(self.render_titlebar_buffer_tab(index, tab, colors, cx));
        }
        strip
    }

    /// Dismiss the title-bar tab hover popover immediately.
    pub(super) fn dismiss_tab_hover_popover(&mut self) {
        self.tab_popover_seq = self.tab_popover_seq.wrapping_add(1);
        self.hovered_tab_popover = None;
        self.tab_pill_hovered = None;
        self.tab_popover_hovered = false;
    }

    /// Schedule hiding the tab hover popover after a short grace period so the
    /// pointer can move smoothly from the tab pill down into the popover card.
    fn schedule_tab_hover_popover_close(&mut self, cx: &mut Context<Self>) {
        self.tab_popover_seq = self.tab_popover_seq.wrapping_add(1);
        let seq = self.tab_popover_seq;
        let timer = cx.background_executor().timer(Duration::from_millis(120));
        cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |ws, cx| {
                if ws.tab_popover_seq == seq
                    && ws.tab_pill_hovered.is_none()
                    && !ws.tab_popover_hovered
                    && ws.hovered_tab_popover.take().is_some()
                {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Cancel any in-flight press-and-hold timer on the title-bar `+` button.
    pub(super) fn cancel_new_tab_hold(&mut self) {
        self.new_tab_hold_seq = self.new_tab_hold_seq.wrapping_add(1);
        self.new_tab_hold_pending = false;
    }

    /// Top-right "+" button in the title bar:
    /// - Quick left-click adds a new workspace tab group defaulting to the
    ///   configured `startup-buffer`.
    /// - Press-and-hold (or right-click) unfolds the Scheme-configurable
    ///   new-buffer dropdown menu (`new-buffer-menu`).
    pub(super) fn render_new_workspace_tab_button(
        &self,
        menu: &NewBufferMenuView,
        _colors: Colors,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = cx.global::<Theme>();
        let glass = cx.global::<crate::settings::Settings>().liquid_glass();
        let foreground = theme.foreground();
        let pill_bg = theme.title_bar_pill_bg();
        let dark = pill_bg.lightness < 0.5;
        let (pill_fill, pill_border, shadows) = Self::titlebar_pill_style(theme);
        let plus_menu_open = menu.open && menu.is_new_workspace_tab();
        let icon_color = if plus_menu_open {
            foreground
        } else {
            foreground.opacity(0.75)
        };
        let bounds_tracker = {
            let bounds_slot = self.new_tab_button_bounds.clone();
            gpui::canvas(
                move |bounds, _window, _cx| {
                    *bounds_slot.borrow_mut() = Some(bounds);
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
        };

        let on_left_down = cx.listener(|this, _ev, _window, cx| {
            this.dismiss_app_menu();
            this.dismiss_tab_hover_popover();
            if this.editor.read(cx).new_buffer_menu_is_open() {
                this.cancel_new_tab_hold();
                this.editor
                    .update(cx, |editor, cx| editor.new_buffer_menu_close(cx));
                cx.stop_propagation();
                return;
            }
            this.editor
                .update(cx, |editor, cx| editor.titlebar_dropdown_close(cx));
            this.new_tab_hold_seq = this.new_tab_hold_seq.wrapping_add(1);
            let seq = this.new_tab_hold_seq;
            this.new_tab_hold_pending = true;
            let timer = cx.background_executor().timer(NEW_TAB_HOLD_DELAY);
            cx.spawn(async move |ws, cx| {
                timer.await;
                let _ = ws.update(cx, |this, cx| {
                    if this.new_tab_hold_pending && this.new_tab_hold_seq == seq {
                        this.new_tab_hold_pending = false;
                        this.editor
                            .update(cx, |editor, cx| editor.new_buffer_menu_open_by_hold(cx));
                        cx.notify();
                    }
                });
            })
            .detach();
            cx.stop_propagation();
        });

        let on_left_up = cx.listener(|this, _ev, _window, cx| {
            if this.new_tab_hold_pending {
                this.cancel_new_tab_hold();
                this.editor
                    .update(cx, |editor, cx| editor.new_workspace_tab(cx));
            } else if this.editor.read(cx).new_buffer_menu_opened_by_hold() {
                // Released right on `+` after the menu unfolded: keep the menu
                // open so the user can click an item or use arrow keys.
                this.editor.update(cx, |editor, _| {
                    editor.clear_new_buffer_menu_opened_by_hold()
                });
            }
            cx.stop_propagation();
        });

        let on_right_down = cx.listener(|this, _ev, _window, cx| {
            this.dismiss_app_menu();
            this.dismiss_tab_hover_popover();
            this.cancel_new_tab_hold();
            if this.editor.read(cx).new_buffer_menu_is_open() {
                this.editor
                    .update(cx, |editor, cx| editor.new_buffer_menu_close(cx));
            } else {
                this.editor
                    .update(cx, |editor, cx| editor.new_buffer_menu_open(cx));
            }
            cx.stop_propagation();
        });

        if glass {
            let group_name: SharedString = "titlebar-new-tab-group".into();
            let hover_rim =
                crate::glass::specular_rim_gradient(dark, crate::glass::RimIntensity::Hover);
            let active_rim =
                crate::glass::specular_rim_gradient(dark, crate::glass::RimIntensity::Active);
            let hover_fill =
                crate::glass::pill_fill(pill_bg, dark, crate::glass::RimIntensity::Hover);
            let hover_shadows = shadows.clone();
            let mut inner = div()
                .size_full()
                .rounded(px(7.))
                .rounded_smoothing_ios()
                .flex()
                .items_center()
                .justify_center()
                .group_hover(group_name.clone(), move |style| style.bg(hover_fill))
                .child(
                    gpui::svg()
                        .path("icons/plus.svg")
                        .size(px(15.))
                        .text_color(icon_color),
                );
            if plus_menu_open {
                inner = inner.bg(pill_fill);
            }
            let mut btn = div()
                .id("titlebar-new-workspace-tab")
                .group(group_name)
                .relative()
                .occlude()
                .flex_none()
                .size(px(30.))
                .p(px(1.))
                .rounded(px(8.))
                .rounded_smoothing_ios()
                .bg(gpui::transparent_black())
                .cursor(gpui::CursorStyle::PointingHand)
                .hover(move |style| style.bg(hover_rim).shadow(hover_shadows.clone()))
                .on_mouse_down(gpui::MouseButton::Left, on_left_down)
                .on_mouse_up(gpui::MouseButton::Left, on_left_up)
                .on_mouse_down(gpui::MouseButton::Right, on_right_down)
                .child(bounds_tracker)
                .child(inner);
            if plus_menu_open {
                btn = btn.bg(active_rim).shadow(shadows);
            }
            return btn;
        }
        let hover_shadows = shadows.clone();
        let mut btn = div()
            .id("titlebar-new-workspace-tab")
            .relative()
            .occlude()
            .flex_none()
            .size(px(30.))
            .rounded(px(8.))
            .rounded_smoothing_ios()
            .border_1()
            .border_color(gpui::transparent_black())
            .flex()
            .items_center()
            .justify_center()
            .cursor(gpui::CursorStyle::PointingHand)
            .hover(move |style| {
                style
                    .bg(pill_fill)
                    .border_color(pill_border)
                    .shadow(hover_shadows.clone())
            })
            .on_mouse_down(gpui::MouseButton::Left, on_left_down)
            .on_mouse_up(gpui::MouseButton::Left, on_left_up)
            .on_mouse_down(gpui::MouseButton::Right, on_right_down)
            .child(bounds_tracker)
            .child(
                gpui::svg()
                    .path("icons/plus.svg")
                    .size(px(15.))
                    .text_color(icon_color),
            );
        if plus_menu_open {
            btn = btn.bg(pill_fill).border_color(pill_border).shadow(shadows);
        }
        btn
    }

    /// Build the floating new-buffer dropdown menu panel shared by the
    /// title-bar `+` button and pane header split buttons.
    fn build_new_buffer_menu_panel(
        &self,
        view: &NewBufferMenuView,
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = cx.global::<Theme>();
        let foreground = theme.foreground();
        let mut hairline = colors.dim;
        hairline.alpha *= 0.38;
        let mut hover_bg = colors.dim;
        hover_bg.alpha = 0.16;
        let glass = cx.global::<crate::settings::Settings>().liquid_glass();
        let dark = crate::glass::is_dark(colors.mode_line_bg);
        let row_hover_bg = if glass {
            crate::glass::interactive_row_hover_bg(colors.dim, dark)
        } else {
            hover_bg.into()
        };

        #[cfg(test)]
        self.new_buffer_menu_item_bounds.borrow_mut().clear();

        let mut panel = div()
            .min_w(px(212.))
            .max_w(px(280.))
            .py(px(5.))
            .flex()
            .flex_col()
            .whitespace_nowrap()
            .overflow_hidden()
            .text_size(px(12.5))
            .text_color(foreground)
            .on_scroll_wheel(|_ev, _window, cx| cx.stop_propagation())
            .on_mouse_down(gpui::MouseButton::Left, |_ev, _window, cx| {
                cx.stop_propagation()
            })
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|this, _ev, _window, cx| {
                    this.editor.update(cx, |editor, _| {
                        editor.clear_new_buffer_menu_opened_by_hold()
                    });
                    cx.stop_propagation();
                }),
            );

        if !glass {
            panel = panel
                .bg(colors.mode_line_bg)
                .border_1()
                .border_color(hairline)
                .rounded_lg()
                .shadow_md();
        }

        for row in &view.rows {
            match row {
                NewBufferMenuRow::Separator => {
                    panel = panel.child(div().my(px(4.)).mx(px(8.)).h(px(1.)).bg(hairline));
                }
                NewBufferMenuRow::Item {
                    label,
                    icon,
                    selectable_index,
                    ..
                } => {
                    let sel_idx = *selectable_index;
                    let is_selected = view.selected == Some(sel_idx);
                    #[cfg(test)]
                    let item_bounds_tracker = {
                        let map = self.new_buffer_menu_item_bounds.clone();
                        gpui::canvas(
                            move |bounds, _window, _cx| {
                                map.borrow_mut().insert(sel_idx, bounds);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0()
                    };
                    let mut item = div()
                        .id(("titlebar-new-buffer-menu-item", sel_idx))
                        .relative()
                        .mx(px(5.))
                        .px(px(8.))
                        .h(px(28.))
                        .rounded(px(6.))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.))
                        .cursor(gpui::CursorStyle::PointingHand)
                        .hover(move |style| style.bg(row_hover_bg))
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(move |this, _ev, _window, cx| {
                                this.editor.update(cx, |editor, cx| {
                                    editor.new_buffer_menu_activate(sel_idx, cx)
                                });
                                cx.stop_propagation();
                            }),
                        )
                        .on_mouse_up(
                            gpui::MouseButton::Left,
                            cx.listener(move |this, _ev, _window, cx| {
                                if this.editor.read(cx).new_buffer_menu_opened_by_hold() {
                                    this.editor.update(cx, |editor, cx| {
                                        editor.new_buffer_menu_activate(sel_idx, cx)
                                    });
                                }
                                cx.stop_propagation();
                            }),
                        )
                        .child(crate::tab_icons::render_tab_icon(*icon, 18., false))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(foreground)
                                .child(label.clone()),
                        );
                    #[cfg(test)]
                    {
                        item = item.child(item_bounds_tracker);
                    }
                    if is_selected {
                        item = item.bg(row_hover_bg);
                    }
                    panel = panel.child(item);
                }
            }
        }

        if glass {
            crate::glass::floating_glass_panel(panel, colors.mode_line_bg, px(12.), dark)
                .into_any_element()
        } else {
            panel.into_any_element()
        }
    }

    /// Floating dropdown menu anchored directly beneath the title-bar `+`
    /// button when opened via press-and-hold (or right-click), listing
    /// Scheme-configurable buffer types, horizontal group dividers, and
    /// detected AI coding agents.
    pub(super) fn render_new_buffer_menu(
        &self,
        view: &NewBufferMenuView,
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let panel_shell = self.build_new_buffer_menu_panel(view, colors, cx);

        gpui::deferred(
            div()
                .occlude()
                .absolute()
                .top(TITLE_BAR_HEIGHT - px(2.))
                .right_0()
                .child(panel_shell),
        )
        .priority(2)
        .into_any_element()
    }

    /// Floating dropdown menu anchored beneath (or above, when near the bottom
    /// viewport edge) a pane header's Split Right / Split Down button when
    /// opened via press-and-hold (or right-click).
    pub(super) fn render_split_new_buffer_menu(
        &self,
        view: &NewBufferMenuView,
        anchor: Bounds<Pixels>,
        viewport: gpui::Size<Pixels>,
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let panel_shell = self.build_new_buffer_menu_panel(view, colors, cx);
        let est_height: f32 = view
            .rows
            .iter()
            .map(|row| match row {
                NewBufferMenuRow::Separator => 9.0,
                NewBufferMenuRow::Item { .. } => 28.0,
            })
            .sum::<f32>()
            + 12.0;
        let gap = 4.0_f32;
        let margin = 8.0_f32;
        let room_below = f32::from(viewport.height) - f32::from(anchor.bottom()) - gap - margin;
        let room_above = f32::from(anchor.top()) - gap - margin;
        let (corner, pos) = if room_below >= est_height || room_below >= room_above {
            (
                gpui::Anchor::TopRight,
                point(anchor.right(), anchor.bottom() + px(gap)),
            )
        } else {
            (
                gpui::Anchor::BottomRight,
                point(anchor.right(), anchor.top() - px(gap)),
            )
        };

        gpui::deferred(
            gpui::anchored()
                .anchor(corner)
                .position(pos)
                .snap_to_window_with_margin(px(margin))
                .child(div().occlude().child(panel_shell)),
        )
        .priority(2)
        .into_any_element()
    }

    /// One workspace / buffer pill tab in the title bar. Active tab gets the
    /// signature accent-tinted glass capsule + matching specular rim; inactive
    /// tabs sit quietly without a resting border and lift into a soft neutral
    /// glass pill on hover. Multi-panel workspaces display a receding stack of
    /// up to 2 upright icons (focused buffer in front), and hovering any tab
    /// reveals a popover listing all buffers inside it. Left-click activates,
    /// right-click opens the context menu, and middle-click or the hover close
    /// "×" button closes the tab.
    fn render_titlebar_buffer_tab(
        &self,
        index: usize,
        tab: &TitlebarTab,
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = cx.global::<Theme>();
        let foreground = theme.foreground();
        let unread_dot = Self::unread_dot_color(theme);
        let pill_bg = theme.title_bar_pill_bg();
        let pill_border = theme.title_bar_pill_border();
        let tab_accent = theme.title_bar_tab_accent();
        let dark = pill_bg.lightness < 0.5;
        let active_shadows = crate::glass::active_tab_shadows(tab_accent, dark);

        let inactive_fg = if tab.dimmed {
            colors.dim
        } else {
            foreground.opacity(0.72)
        };
        let close_fg = foreground.opacity(0.58);
        let close_hover_fg = foreground.opacity(0.95);
        let close_hover_bg = foreground.opacity(if dark { 0.14 } else { 0.10 });

        let tab_group: SharedString = format!("titlebar-buffer-tab-{index}").into();
        let close_group: SharedString = format!("titlebar-buffer-tab-close-{index}").into();

        let target_left = tab.target.clone();
        let target_right = tab.target.clone();
        let target_mid = tab.target.clone();
        let target_close = tab.target.clone();
        let bounds_map = self.tab_pill_bounds.clone();
        let bounds_tracker = gpui::canvas(
            move |bounds, _window, _cx| {
                bounds_map.borrow_mut().insert(index, bounds);
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0();

        let icon_el = crate::tab_icons::render_stacked_tab_icons(&tab.icons, 22., tab.dimmed);
        let label_el = if let Some(subtitle) = &tab.subtitle {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.))
                .overflow_hidden()
                .whitespace_nowrap()
                .child(
                    div()
                        .flex_none()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(tab.label.clone()),
                )
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_color(colors.dim)
                        .font_weight(gpui::FontWeight::NORMAL)
                        .child(subtitle.clone()),
                )
        } else {
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(tab.label.clone())
        };

        let close_button = div()
            .id(("titlebar-buffer-tab-close", index))
            .group(close_group.clone())
            .absolute()
            .inset_0()
            .rounded(px(4.))
            .flex()
            .items_center()
            .justify_center()
            .cursor(gpui::CursorStyle::PointingHand)
            .opacity(0.)
            .group_hover(tab_group.clone(), |style| style.opacity(1.))
            .hover(move |style| style.bg(close_hover_bg))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, _ev, _window, cx| {
                    this.dismiss_app_menu();
                    this.dismiss_tab_hover_popover();
                    this.editor.update(cx, |editor, cx| {
                        editor.titlebar_tab_close(&target_close, cx)
                    });
                    cx.stop_propagation();
                }),
            )
            .child(
                gpui::svg()
                    .path("icons/x.svg")
                    .size(px(10.))
                    .text_color(close_fg)
                    .group_hover(close_group, move |style| style.text_color(close_hover_fg)),
            );

        // Fixed-width trailing slot shared by the modified dot (shown at rest)
        // and the close "×" button (revealed on tab hover) so hovering never
        // shifts adjacent tabs.
        let trailing_slot = div()
            .relative()
            .flex_none()
            .size(px(16.))
            .when(tab.modified, |d| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .group_hover(tab_group.clone(), |style| style.opacity(0.))
                        .child(
                            div()
                                .size(px(5.))
                                .rounded_full()
                                .bg(colors.prompt_color.opacity(0.85)),
                        ),
                )
            })
            .child(close_button);

        let active_fg = if tab.dimmed { colors.dim } else { foreground };
        let glass = cx.global::<crate::settings::Settings>().liquid_glass();
        if glass {
            let (rest_rim, hover_rim, rest_fill, hover_fill) = if tab.active {
                (
                    crate::glass::active_tab_rim_gradient(tab_accent, dark, false),
                    crate::glass::active_tab_rim_gradient(tab_accent, dark, true),
                    crate::glass::active_tab_fill(pill_bg, tab_accent, dark, false),
                    crate::glass::active_tab_fill(pill_bg, tab_accent, dark, true),
                )
            } else {
                (
                    gpui::transparent_black().into(),
                    crate::glass::specular_rim_gradient(dark, crate::glass::RimIntensity::Rest)
                        .opacity(0.75),
                    gpui::transparent_black().into(),
                    crate::glass::inactive_tab_hover_fill(pill_bg, dark),
                )
            };

            let inner = div()
                .size_full()
                .pl(px(6.))
                .pr(px(7.))
                .rounded(px(7.))
                .rounded_smoothing_ios()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .bg(rest_fill)
                .group_hover(tab_group.clone(), move |style| {
                    style.bg(hover_fill).text_color(active_fg)
                })
                .child(icon_el)
                .when(tab.unread, |d| d.child(Self::render_unread_dot(unread_dot)))
                .child(label_el)
                .child(trailing_slot);

            let mut pill = div()
                .id(("titlebar-buffer-tab", index))
                .group(tab_group)
                .relative()
                .flex_none()
                .w(px(TITLEBAR_TAB_WIDTH))
                .h(px(32.))
                .p(px(1.))
                .rounded(px(8.))
                .rounded_smoothing_ios()
                .bg(rest_rim)
                .text_size(px(12.5))
                .font_weight(if tab.active {
                    gpui::FontWeight::MEDIUM
                } else {
                    gpui::FontWeight::NORMAL
                })
                .text_color(if tab.active { active_fg } else { inactive_fg })
                .cursor(gpui::CursorStyle::PointingHand)
                .hover(move |style| style.bg(hover_rim))
                .on_hover(cx.listener(move |this, &hovered, _window, cx| {
                    if hovered {
                        this.tab_popover_seq = this.tab_popover_seq.wrapping_add(1);
                        this.tab_pill_hovered = Some(index);
                        this.hovered_tab_popover = Some(index);
                        cx.notify();
                    } else if this.tab_pill_hovered == Some(index) {
                        this.tab_pill_hovered = None;
                        this.schedule_tab_hover_popover_close(cx);
                        cx.notify();
                    }
                }))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _ev, _window, cx| {
                        this.dismiss_app_menu();
                        this.dismiss_tab_hover_popover();
                        this.editor.update(cx, |editor, cx| {
                            editor.titlebar_tab_activate(&target_left, cx)
                        });
                        cx.stop_propagation();
                    }),
                )
                .on_mouse_down(
                    gpui::MouseButton::Right,
                    cx.listener(move |this, ev: &gpui::MouseDownEvent, _window, cx| {
                        this.dismiss_app_menu();
                        this.dismiss_tab_hover_popover();
                        let pos = ev.position;
                        this.editor.update(cx, |editor, cx| {
                            editor.titlebar_tab_open_context_menu(&target_right, pos, cx)
                        });
                        cx.stop_propagation();
                    }),
                )
                .on_mouse_down(
                    gpui::MouseButton::Middle,
                    cx.listener(move |this, _ev, _window, cx| {
                        this.dismiss_app_menu();
                        this.dismiss_tab_hover_popover();
                        this.editor
                            .update(cx, |editor, cx| editor.titlebar_tab_close(&target_mid, cx));
                        cx.stop_propagation();
                    }),
                )
                .child(bounds_tracker)
                .child(inner);

            if tab.active {
                pill = pill.shadow(active_shadows);
            }
            return pill;
        }

        let mut pill = div()
            .id(("titlebar-buffer-tab", index))
            .group(tab_group)
            .relative()
            .flex_none()
            .w(px(TITLEBAR_TAB_WIDTH))
            .h(px(32.))
            .pl(px(6.))
            .pr(px(7.))
            .rounded(px(8.))
            .rounded_smoothing_ios()
            .border_1()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .text_size(px(12.5))
            .cursor(gpui::CursorStyle::PointingHand)
            .on_hover(cx.listener(move |this, &hovered, _window, cx| {
                if hovered {
                    this.tab_popover_seq = this.tab_popover_seq.wrapping_add(1);
                    this.tab_pill_hovered = Some(index);
                    this.hovered_tab_popover = Some(index);
                    cx.notify();
                } else if this.tab_pill_hovered == Some(index) {
                    this.tab_pill_hovered = None;
                    this.schedule_tab_hover_popover_close(cx);
                    cx.notify();
                }
            }))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, _ev, _window, cx| {
                    this.dismiss_app_menu();
                    this.dismiss_tab_hover_popover();
                    this.editor.update(cx, |editor, cx| {
                        editor.titlebar_tab_activate(&target_left, cx)
                    });
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(
                gpui::MouseButton::Right,
                cx.listener(move |this, ev: &gpui::MouseDownEvent, _window, cx| {
                    this.dismiss_app_menu();
                    this.dismiss_tab_hover_popover();
                    let pos = ev.position;
                    this.editor.update(cx, |editor, cx| {
                        editor.titlebar_tab_open_context_menu(&target_right, pos, cx)
                    });
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(
                gpui::MouseButton::Middle,
                cx.listener(move |this, _ev, _window, cx| {
                    this.dismiss_app_menu();
                    this.dismiss_tab_hover_popover();
                    this.editor
                        .update(cx, |editor, cx| editor.titlebar_tab_close(&target_mid, cx));
                    cx.stop_propagation();
                }),
            )
            .child(bounds_tracker)
            .child(icon_el)
            .when(tab.unread, |d| d.child(Self::render_unread_dot(unread_dot)))
            .child(label_el)
            .child(trailing_slot);

        if tab.active {
            let active_bg = crate::glass::active_tab_flat_bg(pill_bg, tab_accent, dark);
            let active_border = crate::glass::active_tab_flat_border(tab_accent, dark);
            let active_hover_bg =
                crate::glass::tint_color(pill_bg, tab_accent, if dark { 0.19 } else { 0.11 });
            let active_hover_border = tab_accent.opacity(if dark { 0.62 } else { 0.40 });
            pill = pill
                .bg(active_bg)
                .border_color(active_border)
                .shadow(active_shadows)
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(active_fg)
                .hover(move |style| style.bg(active_hover_bg).border_color(active_hover_border));
        } else {
            let hover_bg = pill_bg.opacity(0.68);
            let hover_border = pill_border.opacity(0.65);
            pill = pill
                .bg(gpui::transparent_black())
                .border_color(gpui::transparent_black())
                .font_weight(gpui::FontWeight::NORMAL)
                .text_color(inactive_fg)
                .hover(move |style| {
                    style
                        .bg(hover_bg)
                        .border_color(hover_border)
                        .text_color(active_fg)
                });
        }
        pill
    }

    /// Subtle three-dot wave animation shown to the right of a running buffer
    /// in the tab hover popover.
    fn render_running_dots(id_key: usize, color: gpui::Hsla) -> impl IntoElement {
        div()
            .flex_none()
            .h(px(12.))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(3.))
            .with_animation(
                ("tab-popover-running-dots", id_key),
                Animation::new(Duration::from_millis(1100)).repeat(),
                move |mut container, delta| {
                    for dot in 0..3usize {
                        let phase = (delta - dot as f32 * 0.18).rem_euclid(1.0);
                        let pulse = if phase < 0.55 {
                            0.5 - 0.5 * (phase / 0.55 * std::f32::consts::TAU).cos()
                        } else {
                            0.0
                        };
                        let alpha = 0.28 + 0.67 * pulse;
                        let lift = -1.6 * pulse;
                        container = container.child(
                            div()
                                .size(px(3.5))
                                .rounded_full()
                                .relative()
                                .top(px(lift))
                                .bg(color.opacity(alpha)),
                        );
                    }
                    container
                },
            )
    }

    /// Floating hover popover anchored directly beneath the hovered title-bar
    /// tab, listing each buffer/panel inside that tab by icon and name.
    /// Clicking any row jumps straight to that workspace and focuses that panel.
    pub(super) fn render_tab_hover_popover(
        &self,
        tabs: &[TitlebarTab],
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let index = self.hovered_tab_popover?;
        let tab = tabs.get(index)?;
        if tab.buffers.is_empty() {
            return None;
        }
        let anchor_bounds = *self.tab_pill_bounds.borrow().get(&index)?;
        let theme = cx.global::<Theme>();
        let foreground = theme.foreground();
        let unread_dot = Self::unread_dot_color(theme);
        let dark = crate::glass::is_dark(colors.mode_line_bg);
        let mut hairline = colors.dim;
        hairline.alpha *= 0.35;
        let mut hover_bg = colors.dim;
        hover_bg.alpha = 0.16;

        let header = div()
            .w_full()
            .px(px(6.))
            .pb(px(4.))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .overflow_hidden()
            .whitespace_nowrap()
            .when(tab.unread, |d| d.child(Self::render_unread_dot(unread_dot)))
            .child(
                div()
                    .flex_none()
                    .text_size(px(12.5))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(foreground)
                    .child(tab.label.clone()),
            )
            .when_some(tab.subtitle.clone(), |d, sub| {
                d.child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(12.))
                        .text_color(colors.dim)
                        .child(sub),
                )
            });

        let glass = cx.global::<crate::settings::Settings>().liquid_glass();
        let row_hover_bg = if glass {
            crate::glass::interactive_row_hover_bg(colors.dim, dark)
        } else {
            hover_bg.into()
        };

        let mut rows = div().w_full().flex().flex_col().gap(px(2.));
        for (row_idx, item) in tab.buffers.iter().enumerate() {
            let target = tab.target.clone();
            let pane_id = item.pane_id;
            let row = div()
                .id(("tab-hover-popover-row", row_idx))
                .w_full()
                .px(px(6.))
                .py(px(5.))
                .rounded(px(7.))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .cursor(gpui::CursorStyle::PointingHand)
                .hover(move |s| s.bg(row_hover_bg))
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _ev, _window, cx| {
                        this.dismiss_app_menu();
                        this.dismiss_tab_hover_popover();
                        this.editor
                            .update(cx, |editor, cx| match (&target, pane_id) {
                                (TitlebarTabTarget::Workspace { id }, Some(pid)) => {
                                    editor.activate_workspace_pane(*id, pid, cx);
                                }
                                (
                                    TitlebarTabTarget::RemoteTabGroup { alias, group_id },
                                    Some(pid),
                                ) => {
                                    editor.multiplexer_open_remote_tab_group(
                                        alias,
                                        *group_id,
                                        Some(pid),
                                        cx,
                                    );
                                }
                                _ => editor.titlebar_tab_activate(&target, cx),
                            });
                        cx.stop_propagation();
                    }),
                )
                .child(div().flex_none().child(crate::tab_icons::render_tab_icon(
                    item.icon, 18., tab.dimmed,
                )))
                .when(item.unread, |d| {
                    d.child(Self::render_unread_dot(unread_dot))
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(12.5))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(foreground)
                        .child(item.title.clone()),
                )
                .when(item.running, |d| {
                    d.child(Self::render_running_dots(row_idx, foreground))
                });
            rows = rows.child(row);
        }

        let card_body = div()
            .min_w(px(200.))
            .max_w(px(300.))
            .p(px(8.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .text_color(foreground)
            .child(header)
            .child(rows);
        let card = if glass {
            crate::glass::floating_glass_panel(card_body, colors.mode_line_bg, px(12.), dark)
        } else {
            card_body
                .bg(colors.mode_line_bg)
                .border_1()
                .border_color(hairline)
                .rounded_lg()
                .shadow_md()
        };

        // Invisible 6px top hover bridge connects the bottom of the tab pill to
        // the popover card so moving downward never flickers hover off.
        let popover_shell = div()
            .id("titlebar-tab-hover-popover")
            .occlude()
            .pt(px(6.))
            .on_hover(cx.listener(|this, &hovered, _window, cx| {
                this.tab_popover_hovered = hovered;
                if hovered {
                    this.tab_popover_seq = this.tab_popover_seq.wrapping_add(1);
                } else {
                    this.schedule_tab_hover_popover_close(cx);
                }
            }))
            .on_scroll_wheel(|_ev, _window, cx| cx.stop_propagation())
            .child(card);

        Some(
            gpui::deferred(
                gpui::anchored()
                    .position(point(anchor_bounds.left(), anchor_bounds.bottom()))
                    .snap_to_window()
                    .child(popover_shell),
            )
            .priority(4)
            .into_any_element(),
        )
    }

    /// The unfolded tab-group/buffer switcher popover: filter input at top and
    /// scrollable groups ("Default", remote multiplexer hosts, and a collapsible
    /// "Special" section for internal/companion buffers).
    pub(super) fn render_buffer_switcher_menu(
        &self,
        view: &BufferSwitcherView,
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = cx.global::<Theme>();
        let foreground = theme.foreground();
        let mut hairline = colors.dim;
        hairline.alpha *= 0.38;
        let mut hover_bg = colors.dim;
        hover_bg.alpha = 0.16;
        let active_bg = colors.prompt_color.opacity(0.2);
        let active_selected_bg = colors.prompt_color.opacity(0.3);
        let online_dot = theme.color("magit-label-new", crate::theme::rgb(0x4ec9b0));
        let warning_dot = theme.color("diagnostic-warning", crate::theme::rgb(0xdcdcaa));
        let unread_dot = Self::unread_dot_color(theme);
        let dark = crate::glass::is_dark(colors.mode_line_bg);
        let search_bg = if dark {
            gpui::white().opacity(0.06)
        } else {
            gpui::black().opacity(0.04)
        };

        // Editable filter field with magnifying glass icon and blinking caret.
        let mut caret_color = colors.cursor_color;
        caret_color.alpha *= 0.6;
        let caret_on = self.editor.read(cx).cursor_blink_visible();
        let caret = move || {
            let slot = div().flex_none().w(px(2.)).h(px(13.));
            if caret_on { slot.bg(caret_color) } else { slot }
        };
        let filter_chars: Vec<char> = view.filter.chars().collect();
        let mut search_input = div()
            .w_full()
            .h(px(24.))
            .px_2()
            .rounded(px(7.))
            .bg(search_bg)
            .border_1()
            .border_color(hairline.opacity(0.65))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .overflow_hidden()
            .cursor(gpui::CursorStyle::IBeam)
            .text_size(px(12.))
            .text_color(foreground)
            .child(
                gpui::svg()
                    .path("icons/search.svg")
                    .size(px(12.))
                    .flex_none()
                    .text_color(colors.dim),
            );
        let mut text_track = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_row()
            .items_center()
            .overflow_hidden();
        if filter_chars.is_empty() {
            text_track = text_track.child(caret()).child(
                div()
                    .text_color(colors.dim)
                    .child(SharedString::from("Filter buffers…")),
            );
        } else {
            for (char_index, ch) in filter_chars.iter().enumerate() {
                if char_index == view.cursor {
                    text_track = text_track.child(caret());
                }
                let label: SharedString = ch.to_string().into();
                text_track = text_track.child(
                    div()
                        .flex()
                        .flex_none()
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(move |this, _ev, _window, cx| {
                                this.editor.update(cx, |editor, cx| {
                                    editor.titlebar_dropdown_cursor_set(char_index, cx)
                                });
                                cx.stop_propagation();
                            }),
                        )
                        .child(label),
                );
            }
            if view.cursor >= filter_chars.len() {
                text_track = text_track.child(caret());
            }
            text_track = text_track.child(div().flex_grow(1.).h(px(16.)).on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _ev, _window, cx| {
                    this.editor.update(cx, |editor, cx| {
                        editor.titlebar_dropdown_cursor_set(usize::MAX, cx)
                    });
                    cx.stop_propagation();
                }),
            ));
        }
        search_input = search_input.child(text_track);
        let search_bar = div()
            .h(px(BUFFER_SWITCHER_SEARCH_HEIGHT))
            .flex_none()
            .px_2()
            .border_b_1()
            .border_color(hairline)
            .flex()
            .items_center()
            .child(search_input);

        // Panel shell (liquid glass or solid, matching other floating menus).
        let mut panel = div()
            .w(px(276.))
            .flex()
            .flex_col()
            .whitespace_nowrap()
            .overflow_hidden()
            .text_size(px(12.))
            .text_color(foreground)
            .on_scroll_wheel(|_ev, _window, cx| cx.stop_propagation());

        let glass = cx.global::<crate::settings::Settings>().liquid_glass();
        let row_hover_bg = if glass {
            crate::glass::interactive_row_hover_bg(colors.dim, dark)
        } else {
            hover_bg.into()
        };
        if !glass {
            panel = panel
                .bg(colors.mode_line_bg)
                .border_1()
                .border_color(hairline)
                .rounded_lg()
                .shadow_md();
        }
        panel = panel.child(search_bar);

        // Scrollable grouped list.
        let scrollable = view.content_height > view.max_viewport_height + 0.5;
        if view.groups.is_empty() {
            panel = panel.child(
                div()
                    .px_3()
                    .py(px(10.))
                    .text_color(colors.dim)
                    .child(SharedString::from("No matching buffers")),
            );
        } else {
            let mut list_col = div().w_full().flex().flex_col().flex_none();
            if scrollable {
                list_col = list_col.pr(px(8.)).mt(px(-view.scroll_offset));
            }
            for (group_index, group) in view.groups.iter().enumerate() {
                let is_special_section =
                    matches!(group.status, BufferSwitcherHostStatus::Special { .. });
                let header_icon = match group.status {
                    BufferSwitcherHostStatus::Local => "icons/layers.svg",
                    BufferSwitcherHostStatus::Special { expanded: true, .. } => {
                        "icons/chevron-down.svg"
                    }
                    BufferSwitcherHostStatus::Special {
                        expanded: false, ..
                    } => "icons/chevron-right.svg",
                    _ => "icons/network.svg",
                };
                let host_alias = group.host_alias.clone();
                let mut header = div()
                    .id(("buffer-switcher-host-header", group_index))
                    .h(px(BUFFER_SWITCHER_HEADER_HEIGHT))
                    .flex_none()
                    .pt(px(4.))
                    .mx_1p5()
                    .px_2()
                    .rounded(px(6.))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .cursor(gpui::CursorStyle::PointingHand)
                    .hover(move |s| s.bg(row_hover_bg))
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |this, _ev, _window, cx| {
                            this.editor.update(cx, |editor, cx| {
                                if is_special_section {
                                    editor.buffer_switcher_toggle_special_section(cx)
                                } else {
                                    editor.buffer_switcher_select_host(host_alias.as_deref(), cx)
                                }
                            });
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .min_w_0()
                            .flex_1()
                            .child(
                                gpui::svg()
                                    .path(header_icon)
                                    .size(px(13.))
                                    .flex_none()
                                    .text_color(colors.dim),
                            )
                            .when(group.unread, |d| {
                                d.child(Self::render_unread_dot(unread_dot))
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(px(11.5))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(colors.dim)
                                    .child(group.label.clone()),
                            ),
                    );
                header = match group.status {
                    BufferSwitcherHostStatus::Local => header.child(
                        div()
                            .id("buffer-switcher-local-new")
                            .flex_none()
                            .size(px(20.))
                            .rounded(px(5.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor(gpui::CursorStyle::PointingHand)
                            .hover(move |s| s.bg(hover_bg))
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(|this, _ev, _window, cx| {
                                    this.editor.update(cx, |editor, cx| {
                                        editor.buffer_switcher_new_buffer(cx)
                                    });
                                    cx.stop_propagation();
                                }),
                            )
                            .child(
                                gpui::svg()
                                    .path("icons/plus.svg")
                                    .size(px(12.))
                                    .text_color(colors.dim),
                            ),
                    ),
                    BufferSwitcherHostStatus::Connected => header.child(
                        div()
                            .flex_none()
                            .size(px(6.))
                            .mr(px(4.))
                            .rounded_full()
                            .bg(online_dot),
                    ),
                    BufferSwitcherHostStatus::Connecting => header.child(
                        div()
                            .flex_none()
                            .size(px(6.))
                            .mr(px(4.))
                            .rounded_full()
                            .bg(warning_dot),
                    ),
                    BufferSwitcherHostStatus::Offline => header.child(
                        gpui::svg()
                            .path("icons/zap-off.svg")
                            .size(px(13.))
                            .flex_none()
                            .mr(px(2.))
                            .text_color(colors.dim.opacity(0.75)),
                    ),
                    BufferSwitcherHostStatus::Special { count, .. } => header.child(
                        div()
                            .flex_none()
                            .mr(px(4.))
                            .text_size(px(11.))
                            .text_color(colors.dim.opacity(0.75))
                            .child(SharedString::from(count.to_string())),
                    ),
                };
                list_col = list_col.child(header);

                for row in &group.rows {
                    let check_slot = div()
                        .w(px(14.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(row.active, |d| {
                            d.text_color(colors.prompt_color)
                                .text_size(px(11.5))
                                .font_weight(gpui::FontWeight::BOLD)
                                .child(SharedString::from("✓"))
                        });
                    let label_el = div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_color(if row.dimmed { colors.dim } else { foreground })
                        .font_weight(if row.dimmed {
                            gpui::FontWeight::NORMAL
                        } else {
                            gpui::FontWeight::MEDIUM
                        })
                        .child(row.label.clone());

                    let base = div()
                        .h(px(BUFFER_SWITCHER_ROW_HEIGHT))
                        .flex_none()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.))
                        .mx_1p5()
                        .px_2()
                        .rounded(px(6.))
                        .child(check_slot)
                        .when_some(row.icon, |d, icon| {
                            d.child(crate::tab_icons::render_tab_icon(icon, 18., row.dimmed))
                        })
                        .when(row.unread, |d| d.child(Self::render_unread_dot(unread_dot)))
                        .child(label_el)
                        .when(row.modified, |d| {
                            d.child(
                                div()
                                    .flex_none()
                                    .size(px(5.))
                                    .rounded_full()
                                    .bg(colors.prompt_color.opacity(0.85)),
                            )
                        });

                    if let Some(sel_idx) = row.selectable_index {
                        let is_selected = view.selected == Some(sel_idx);
                        let mut item = base
                            .id(("buffer-switcher-row", sel_idx))
                            .cursor(gpui::CursorStyle::PointingHand)
                            .hover(move |style| style.bg(row_hover_bg))
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(move |this, _ev, _window, cx| {
                                    this.editor.update(cx, |editor, cx| {
                                        editor.buffer_switcher_activate(sel_idx, cx)
                                    });
                                    cx.stop_propagation();
                                }),
                            )
                            .on_mouse_down(
                                gpui::MouseButton::Right,
                                cx.listener(move |this, ev: &gpui::MouseDownEvent, _window, cx| {
                                    let pos = ev.position;
                                    this.editor.update(cx, |editor, cx| {
                                        editor.buffer_switcher_open_context_menu(sel_idx, pos, cx)
                                    });
                                    cx.stop_propagation();
                                }),
                            );
                        if row.active && is_selected {
                            item = item.bg(active_selected_bg);
                        } else if is_selected {
                            item = item.bg(row_hover_bg);
                        } else if row.active {
                            item = item.bg(active_bg);
                        }
                        list_col = list_col.child(item);
                    } else {
                        list_col = list_col.child(base);
                    }
                }
                list_col = list_col.child(div().h(px(BUFFER_SWITCHER_GROUP_GAP)).flex_none());
            }

            if scrollable {
                let viewport_h = view.max_viewport_height;
                let max_scroll = (view.content_height - viewport_h).max(1.0);
                let thumb_h =
                    ((viewport_h / view.content_height) * viewport_h).clamp(20.0, viewport_h);
                let thumb_top = (view.scroll_offset / max_scroll) * (viewport_h - thumb_h);
                let mut thumb_color = colors.dim;
                thumb_color.alpha = (thumb_color.alpha * 0.65).max(0.25);
                panel = panel.child(
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .h(px(viewport_h))
                        .overflow_hidden()
                        .on_scroll_wheel(cx.listener(
                            move |this, ev: &gpui::ScrollWheelEvent, _window, cx| {
                                let delta_y = f32::from(
                                    ev.delta.pixel_delta(px(BUFFER_SWITCHER_ROW_HEIGHT)).y,
                                );
                                this.editor.update(cx, |editor, cx| {
                                    editor.buffer_switcher_scroll(delta_y, viewport_h, cx)
                                });
                                cx.stop_propagation();
                            },
                        ))
                        .child(list_col)
                        .child(
                            div()
                                .absolute()
                                .top(px(thumb_top))
                                .right(px(3.))
                                .w(px(4.))
                                .h(px(thumb_h))
                                .rounded_full()
                                .bg(thumb_color),
                        ),
                );
            } else {
                panel = panel.child(list_col.pb_1());
            }
        }

        let panel_shell = if glass {
            crate::glass::floating_glass_panel(panel, colors.mode_line_bg, px(12.), dark)
        } else {
            panel
        };

        gpui::deferred(
            div()
                .occlude()
                .absolute()
                .top(TITLE_BAR_HEIGHT - px(2.))
                .left_0()
                .child(panel_shell),
        )
        .priority(1)
        .into_any_element()
    }

    /// The full-window transparent backdrop behind an unfolded title-bar
    /// dropdown (workspace switcher or `+` new-buffer menu): folds it on any
    /// stray click, or when releasing a press-and-hold drag outside both the
    /// dropdown panel and the `+` button itself.
    pub(super) fn render_titlebar_dropdown_backdrop(
        &self,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        div()
            .occlude()
            .absolute()
            .inset_0()
            .on_scroll_wheel(|_ev, _window, cx| cx.stop_propagation())
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _ev, _window, cx| {
                    this.editor
                        .update(cx, |editor, cx| editor.titlebar_dropdown_close(cx));
                    cx.stop_propagation();
                }),
            )
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|this, ev: &gpui::MouseUpEvent, _window, cx| {
                    let (opened_by_hold, target) = {
                        let editor = this.editor.read(cx);
                        (
                            editor.new_buffer_menu_opened_by_hold(),
                            editor.new_buffer_menu_target(),
                        )
                    };
                    if opened_by_hold {
                        this.editor.update(cx, |editor, _| {
                            editor.clear_new_buffer_menu_opened_by_hold()
                        });
                        // Releasing right on the trigger button (`+` or the
                        // pressed pane split button) keeps the menu open for
                        // subsequent clicking or arrow-key nav; releasing
                        // anywhere else off-menu dismisses it.
                        let released_on_trigger = match target {
                            NewBufferMenuTarget::NewWorkspaceTab => this
                                .new_tab_button_bounds
                                .borrow()
                                .is_some_and(|b| b.contains(&ev.position)),
                            NewBufferMenuTarget::SplitPane { anchor, .. } => {
                                anchor.contains(&ev.position)
                            }
                        };
                        if !released_on_trigger {
                            this.editor
                                .update(cx, |editor, cx| editor.titlebar_dropdown_close(cx));
                        }
                        cx.stop_propagation();
                    }
                }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use gpui::{
        Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, ScrollDelta, ScrollWheelEvent,
        TestAppContext, TouchPhase, point, px,
    };

    use super::*;

    #[gpui::test]
    fn titlebar_buffer_tabs_scroll_horizontally_when_overflowing(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let (ws, vcx) = cx.add_window_view(|_, cx| {
            let editor = cx.new(Editor::new);
            Workspace::new(editor, cx)
        });

        // Create 20 normal local buffers so the tabs easily overflow the title bar.
        ws.update(vcx, |w, cx| {
            w.editor.update(cx, |e, cx| {
                for _ in 0..20 {
                    e.new_empty_buffer(cx);
                }
                // Switch back to the first tab so scroll starts at 0.
                let first = e.titlebar_tabs()[0].target.clone();
                e.titlebar_tab_activate(&first, cx);
            });
        });

        vcx.run_until_parked();
        let _ = vcx.refresh();
        vcx.run_until_parked();

        let (bounds, max_x, initial_x) = ws.read_with(vcx, |w, _| {
            (
                w.tabs_scroll_handle.bounds(),
                w.tabs_scroll_handle.max_offset().x,
                w.tabs_scroll_handle.offset().x,
            )
        });
        assert!(
            max_x > px(0.),
            "expected overflowing tabs to have positive max horizontal scroll, got {max_x:?} (bounds: {bounds:?})"
        );
        assert_eq!(initial_x, px(0.));

        // Hover directly over a tab pill inside the strip and scroll right via horizontal delta.
        let over_tab = point(
            bounds.origin.x + px(40.),
            bounds.origin.y + bounds.size.height / 2.,
        );
        vcx.simulate_event(ScrollWheelEvent {
            position: over_tab,
            delta: ScrollDelta::Pixels(point(px(-120.), px(0.))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
        });
        vcx.run_until_parked();
        let after_horiz = ws.read_with(vcx, |w, _| w.tabs_scroll_handle.offset().x);
        assert!(
            after_horiz < px(0.),
            "horizontal scroll over tab pill should scroll right, got {after_horiz:?}"
        );

        // Vertical wheel scroll over the tab pill should also scroll horizontally.
        vcx.simulate_event(ScrollWheelEvent {
            position: over_tab,
            delta: ScrollDelta::Pixels(point(px(0.), px(-80.))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
        });
        vcx.run_until_parked();
        let after_vert = ws.read_with(vcx, |w, _| w.tabs_scroll_handle.offset().x);
        assert!(
            after_vert < after_horiz,
            "vertical scroll wheel over tab pill should scroll further right ({after_vert:?} vs {after_horiz:?})"
        );

        // Scrolling back left returns toward 0.
        vcx.simulate_event(ScrollWheelEvent {
            position: over_tab,
            delta: ScrollDelta::Pixels(point(px(1000.), px(0.))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
        });
        vcx.run_until_parked();
        let back_left = ws.read_with(vcx, |w, _| w.tabs_scroll_handle.offset().x);
        assert_eq!(back_left, px(0.));
    }

    #[gpui::test]
    fn titlebar_buffer_tabs_uniform_width_and_hover_close_button(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let (ws, vcx) = cx.add_window_view(|_, cx| {
            let editor = cx.new(Editor::new);
            Workspace::new(editor, cx)
        });

        // Open 3 buffers with very different name lengths so uniform sizing is
        // exercised alongside the hover close button.
        let tmp =
            std::env::temp_dir().join(format!("macros-tab-close-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let p1 = tmp.join("a.rs");
        let p2 = tmp.join("very_long_buffer_filename_for_uniform_tab_width.rs");
        let p3 = tmp.join("dirty.rs");
        std::fs::write(&p1, "").unwrap();
        std::fs::write(&p2, "").unwrap();
        std::fs::write(&p3, "initial\n").unwrap();

        for path in [&p1, &p2, &p3] {
            let p = path.clone();
            ws.update(vcx, |w, cx| {
                w.editor.update(cx, |e, cx| e.visit_files(&[p], cx));
            });
            vcx.run_until_parked();
        }

        ws.update(vcx, |w, cx| {
            w.editor.update(cx, |e, cx| {
                // Switch to `dirty.rs` and mark it modified via a real edit.
                let dirty_target = e
                    .titlebar_tabs()
                    .into_iter()
                    .find(|t| t.label == "dirty.rs")
                    .expect("dirty.rs tab opened")
                    .target;
                e.titlebar_tab_activate(&dirty_target, cx);
                e.run_script_blocking("(insert \"unsaved \")", cx);
                assert!(e.is_modified());
                // Switch back to `a.rs` so tab 0 is active.
                let first = e
                    .titlebar_tabs()
                    .into_iter()
                    .find(|t| t.label == "a.rs")
                    .expect("a.rs tab opened")
                    .target;
                e.titlebar_tab_activate(&first, cx);
            });
        });

        vcx.run_until_parked();
        let _ = vcx.refresh();
        vcx.run_until_parked();

        let bounds = ws.read_with(vcx, |w, _| w.tabs_scroll_handle.bounds());
        let expected_strip_w =
            3.0 * TITLEBAR_TAB_WIDTH + 2.0 * TITLEBAR_TAB_GAP + 2.0 * TITLEBAR_TAB_STRIP_PAD_X;
        assert!(
            (f32::from(bounds.size.width) - expected_strip_w).abs() < 2.0,
            "expected 3 uniform-width tabs (~{expected_strip_w}px), got {:?}",
            bounds.size.width
        );

        let mid_y = bounds.origin.y + bounds.size.height / 2.;
        let tab_left_x = |idx: usize| {
            bounds.origin.x
                + px(TITLEBAR_TAB_STRIP_PAD_X + idx as f32 * (TITLEBAR_TAB_WIDTH + TITLEBAR_TAB_GAP))
        };
        // Close button occupies the right 16px slot inset 5px from the right border.
        let tab_close_pos =
            |idx: usize| point(tab_left_x(idx) + px(TITLEBAR_TAB_WIDTH - 14.), mid_y);
        let tab_label_pos = |idx: usize| point(tab_left_x(idx) + px(30.), mid_y);

        // 1. Hover and click the close "×" on inactive tab 1: closes that buffer
        //    WITHOUT activating it (tab 0 `a.rs` remains active).
        let close_1 = tab_close_pos(1);
        vcx.simulate_event(MouseMoveEvent {
            position: close_1,
            pressed_button: None,
            modifiers: Modifiers::default(),
        });
        vcx.run_until_parked();
        vcx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: close_1,
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        });
        vcx.run_until_parked();
        let _ = vcx.refresh();
        vcx.run_until_parked();

        let (active_name, labels): (String, Vec<String>) = ws.read_with(vcx, |w, cx| {
            let e = w.editor.read(cx);
            (
                e.buffer_name().to_string(),
                e.titlebar_tabs()
                    .into_iter()
                    .map(|t| t.label.to_string())
                    .collect(),
            )
        });
        assert_eq!(active_name, "a.rs");
        assert_eq!(labels, vec!["a.rs", "dirty.rs"]);
        let bounds_after_close = ws.read_with(vcx, |w, _| w.tabs_scroll_handle.bounds());
        let expected_two_tabs_w =
            2.0 * TITLEBAR_TAB_WIDTH + TITLEBAR_TAB_GAP + 2.0 * TITLEBAR_TAB_STRIP_PAD_X;
        assert!(
            (f32::from(bounds_after_close.size.width) - expected_two_tabs_w).abs() < 2.0,
            "expected 2 uniform-width tabs (~{expected_two_tabs_w}px), got {:?}",
            bounds_after_close.size.width
        );

        // 2. Clicking the label area of tab 1 (`dirty.rs`) activates it rather
        //    than closing it.
        let label_1 = tab_label_pos(1);
        vcx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: label_1,
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        });
        vcx.run_until_parked();
        let _ = vcx.refresh();
        vcx.run_until_parked();

        let active_name = ws.read_with(vcx, |w, cx| w.editor.read(cx).buffer_name().to_string());
        assert_eq!(active_name, "dirty.rs");

        // 3. Hovering and clicking the close "×" on modified `dirty.rs` opens the
        //    confirmation minibuffer instead of silently discarding edits.
        let close_dirty = tab_close_pos(1);
        vcx.simulate_event(MouseMoveEvent {
            position: close_dirty,
            pressed_button: None,
            modifiers: Modifiers::default(),
        });
        vcx.run_until_parked();
        vcx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: close_dirty,
            modifiers: Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        });
        vcx.run_until_parked();

        let (has_confirm, still_open) = ws.read_with(vcx, |w, cx| {
            let e = w.editor.read(cx);
            (
                e.minibuffer_view().is_some(),
                e.titlebar_tabs().iter().any(|t| t.label == "dirty.rs"),
            )
        });
        assert!(has_confirm, "closing modified tab should prompt to confirm");
        assert!(
            still_open,
            "modified tab should remain open until confirmed"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[gpui::test]
    fn titlebar_default_tab_matches_tab_width(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let (ws, vcx) = cx.add_window_view(|_, cx| {
            let editor = cx.new(Editor::new);
            Workspace::new(editor, cx)
        });

        // Open a regular buffer and a second workspace tab group so the title
        // bar renders the Default switcher pill alongside workspace tab pills.
        ws.update(vcx, |w, cx| {
            w.editor.update(cx, |e, cx| {
                e.new_empty_buffer(cx);
                e.new_workspace_tab(cx);
            });
        });

        for glass in [true, false] {
            vcx.update(|_, cx| {
                cx.global_mut::<crate::settings::Settings>().set(
                    "liquid-glass".into(),
                    crate::settings::OptionValue::Bool(glass),
                );
            });
            vcx.run_until_parked();
            let _ = vcx.refresh();
            vcx.run_until_parked();

            let (trigger_bounds, first_tab_bounds) = ws.read_with(vcx, |w, _| {
                (
                    *w.switcher_trigger_bounds.borrow(),
                    w.tab_pill_bounds.borrow().get(&0).copied(),
                )
            });
            let trigger_w = f32::from(
                trigger_bounds
                    .expect("Default switcher pill bounds recorded")
                    .size
                    .width,
            );
            let tab_w = f32::from(
                first_tab_bounds
                    .expect("titlebar tab pill bounds recorded")
                    .size
                    .width,
            );
            // `absolute().inset_0()` spans the element's padding box: full
            // `TITLEBAR_TAB_WIDTH` under Liquid Glass (1px padding, no border)
            // and `TITLEBAR_TAB_WIDTH - 2.0` inside `.border_1()` otherwise.
            let expected_w = if glass {
                TITLEBAR_TAB_WIDTH
            } else {
                TITLEBAR_TAB_WIDTH - 2.0
            };
            assert!(
                (trigger_w - expected_w).abs() < 1.0,
                "expected Default tab padding-box width ~{expected_w}px (glass={glass}), got {trigger_w}px"
            );
            assert!(
                (trigger_w - tab_w).abs() < 1.0,
                "expected Default tab width ({trigger_w}px) to match title-bar tab width ({tab_w}px) (glass={glass})"
            );
        }
    }

    #[gpui::test]
    fn titlebar_plus_quick_click_vs_hold_click_menu(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        cx.update(|cx| {
            cx.global_mut::<crate::settings::Settings>().set(
                "startup-buffer".into(),
                crate::settings::OptionValue::Str("scratch".into()),
            );
        });
        let (ws, vcx) = cx.add_window_view(|_, cx| {
            let editor = cx.new(Editor::new);
            Workspace::new(editor, cx)
        });

        // Start with one primary buffer so new workspace tabs create a 2nd tab.
        ws.update(vcx, |w, cx| {
            w.editor.update(cx, |e, cx| {
                e.new_buffer_menu_set_detected_agents_for_test(vec![(
                    crate::terminal_name::AiAgent::Claude,
                    "claude".to_string(),
                )]);
                e.new_empty_buffer(cx);
            });
        });
        vcx.run_until_parked();
        let _ = vcx.refresh();
        vcx.run_until_parked();

        let plus_bounds = ws
            .read_with(vcx, |w, _| *w.new_tab_button_bounds.borrow())
            .expect("+ button bounds recorded");
        let plus_center = plus_bounds.center();

        // 1. Quick click (down + immediate up before NEW_TAB_HOLD_DELAY):
        //    does NOT open the menu, immediately creates a new workspace tab.
        vcx.simulate_event(MouseDownEvent {
            position: plus_center,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        vcx.simulate_event(gpui::MouseUpEvent {
            position: plus_center,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
        });
        vcx.run_until_parked();
        let (menu_open, active_name) = ws.read_with(vcx, |w, cx| {
            let e = w.editor.read(cx);
            (e.new_buffer_menu_is_open(), e.buffer_name().to_string())
        });
        assert!(!menu_open, "quick click must not open the hold-click menu");
        assert_eq!(active_name, "*scratch*");

        // 2. Hold click on `+`: down, advance clock past hold threshold -> menu opens;
        //    release on `+` keeps the menu open; clicking "Spreadsheet" creates it.
        vcx.simulate_event(MouseDownEvent {
            position: plus_center,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        vcx.background_executor
            .advance_clock(NEW_TAB_HOLD_DELAY + Duration::from_millis(50));
        vcx.run_until_parked();
        let _ = vcx.refresh();
        vcx.run_until_parked();

        assert!(
            ws.read_with(vcx, |w, cx| w.editor.read(cx).new_buffer_menu_is_open()),
            "holding `+` past threshold should open the new-buffer dropdown menu"
        );

        // Release on `+` keeps the menu open.
        vcx.simulate_event(gpui::MouseUpEvent {
            position: plus_center,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
        });
        vcx.run_until_parked();
        assert!(
            ws.read_with(vcx, |w, cx| w.editor.read(cx).new_buffer_menu_is_open()),
            "releasing on `+` after hold should leave the menu open for clicking"
        );

        // Click "Spreadsheet" (selectable_index 2).
        let sheet_bounds = ws
            .read_with(vcx, |w, _| {
                w.new_buffer_menu_item_bounds.borrow().get(&2).copied()
            })
            .expect("Spreadsheet row bounds recorded");
        vcx.simulate_event(MouseDownEvent {
            position: sheet_bounds.center(),
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        vcx.run_until_parked();
        let (menu_open, active_name) = ws.read_with(vcx, |w, cx| {
            let e = w.editor.read(cx);
            (e.new_buffer_menu_is_open(), e.buffer_name().to_string())
        });
        assert!(!menu_open);
        assert_eq!(active_name, "[Spreadsheet]");

        // 3. Press-hold-drag-release: hold `+`, then release directly on
        //    "New Text Buffer" (selectable_index 0) without a second click.
        vcx.simulate_event(MouseDownEvent {
            position: plus_center,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        vcx.background_executor
            .advance_clock(NEW_TAB_HOLD_DELAY + Duration::from_millis(50));
        vcx.run_until_parked();
        let _ = vcx.refresh();
        vcx.run_until_parked();
        let text_item_bounds = ws
            .read_with(vcx, |w, _| {
                w.new_buffer_menu_item_bounds.borrow().get(&0).copied()
            })
            .expect("New Text Buffer row bounds recorded");
        vcx.simulate_event(gpui::MouseUpEvent {
            position: text_item_bounds.center(),
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
        });
        vcx.run_until_parked();
        let (menu_open, active_name) = ws.read_with(vcx, |w, cx| {
            let e = w.editor.read(cx);
            (e.new_buffer_menu_is_open(), e.buffer_name().to_string())
        });
        assert!(!menu_open);
        assert_eq!(active_name, "[No Name]<2>");

        // 4. Hold `+`, then drag off into the editor backdrop and release:
        //    dismisses the menu cleanly without creating a new buffer.
        vcx.simulate_event(MouseDownEvent {
            position: plus_center,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        vcx.background_executor
            .advance_clock(NEW_TAB_HOLD_DELAY + Duration::from_millis(50));
        vcx.run_until_parked();
        let _ = vcx.refresh();
        vcx.run_until_parked();
        assert!(ws.read_with(vcx, |w, cx| w.editor.read(cx).new_buffer_menu_is_open()));
        vcx.simulate_event(gpui::MouseUpEvent {
            position: point(px(40.), px(200.)),
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
        });
        vcx.run_until_parked();
        let (menu_open, active_name) = ws.read_with(vcx, |w, cx| {
            let e = w.editor.read(cx);
            (e.new_buffer_menu_is_open(), e.buffer_name().to_string())
        });
        assert!(
            !menu_open,
            "releasing off-menu after hold should dismiss it"
        );
        assert_eq!(active_name, "[No Name]<2>");
    }

    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn titlebar_plus_hold_drag_does_not_start_window_drag_on_macos(cx: &mut TestAppContext) {
        crate::editor::test_context(cx);
        let (ws, vcx) = cx.add_window_view(|_, cx| {
            let editor = cx.new(Editor::new);
            Workspace::new(editor, cx)
        });

        ws.update(vcx, |w, cx| {
            w.editor.update(cx, |e, cx| {
                e.new_buffer_menu_set_detected_agents_for_test(vec![]);
                e.new_empty_buffer(cx);
            });
        });
        vcx.run_until_parked();
        let _ = vcx.refresh();
        vcx.run_until_parked();

        let (plus_bounds, switcher_bounds, tab_bounds) = ws.read_with(vcx, |w, _| {
            (
                w.new_tab_button_bounds
                    .borrow()
                    .expect("+ button bounds recorded"),
                w.switcher_trigger_bounds
                    .borrow()
                    .expect("switcher trigger bounds recorded"),
                *w.tab_pill_bounds
                    .borrow()
                    .get(&0)
                    .expect("first tab bounds recorded"),
            )
        });

        // 1. Hold-clicking `+` and dragging down into the dropdown menu must
        //    never trigger a window drag.
        let plus_center = plus_bounds.center();
        vcx.simulate_event(MouseDownEvent {
            position: plus_center,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        vcx.background_executor
            .advance_clock(NEW_TAB_HOLD_DELAY + Duration::from_millis(50));
        vcx.run_until_parked();
        let _ = vcx.refresh();
        vcx.run_until_parked();
        assert!(ws.read_with(vcx, |w, cx| w.editor.read(cx).new_buffer_menu_is_open()));

        let sheet_bounds = ws
            .read_with(vcx, |w, _| {
                w.new_buffer_menu_item_bounds.borrow().get(&2).copied()
            })
            .expect("Spreadsheet row bounds recorded");
        vcx.simulate_event(MouseMoveEvent {
            position: sheet_bounds.center(),
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::default(),
        });
        vcx.simulate_event(gpui::MouseUpEvent {
            position: sheet_bounds.center(),
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
        });
        vcx.run_until_parked();
        assert_eq!(
            ws.read_with(vcx, |w, _| w.titlebar_drag_starts.get()),
            0,
            "hold-dragging on `+` must not initiate a window drag"
        );
        assert_eq!(
            ws.read_with(vcx, |w, cx| w.editor.read(cx).buffer_name().to_string()),
            "[Spreadsheet]"
        );

        // 2. Clicking on the workspace switcher pill or a buffer tab pill must
        //    not initiate a window drag either.
        vcx.simulate_event(MouseDownEvent {
            position: tab_bounds.center(),
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        vcx.simulate_event(gpui::MouseUpEvent {
            position: tab_bounds.center(),
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
        });
        vcx.simulate_event(MouseDownEvent {
            position: switcher_bounds.center(),
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        vcx.simulate_event(gpui::MouseUpEvent {
            position: switcher_bounds.center(),
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
        });
        // Close the switcher dropdown before testing empty title-bar space.
        vcx.simulate_event(MouseDownEvent {
            position: switcher_bounds.center(),
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        vcx.simulate_event(gpui::MouseUpEvent {
            position: switcher_bounds.center(),
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
        });
        vcx.run_until_parked();
        assert_eq!(
            ws.read_with(vcx, |w, _| w.titlebar_drag_starts.get()),
            0,
            "clicking interactive title-bar pills must not initiate a window drag"
        );

        // 3. Single-clicking empty title-bar space (the spacer just to the left
        //    of `+`) DOES initiate a window drag, while double-clicking takes
        //    the title-bar double-click path instead.
        let empty_titlebar = point(plus_bounds.origin.x - px(20.), plus_center.y);
        vcx.simulate_event(MouseDownEvent {
            position: empty_titlebar,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        vcx.simulate_event(gpui::MouseUpEvent {
            position: empty_titlebar,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
        });
        assert_eq!(
            ws.read_with(vcx, |w, _| w.titlebar_drag_starts.get()),
            1,
            "single-clicking empty title-bar space should initiate a window drag"
        );

        vcx.simulate_event(MouseDownEvent {
            position: empty_titlebar,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 2,
            first_mouse: false,
        });
        vcx.simulate_event(gpui::MouseUpEvent {
            position: empty_titlebar,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 2,
        });
        assert_eq!(
            ws.read_with(vcx, |w, _| w.titlebar_drag_starts.get()),
            1,
            "double-clicking empty title-bar space should run titlebar_double_click, not start a drag"
        );
    }

    #[gpui::test]
    fn split_buttons_quick_click_vs_hold_click_menu(cx: &mut TestAppContext) {
        use crate::editor::SplitAxis;

        crate::editor::test_context(cx);
        cx.update(|cx| {
            cx.bind_keys(crate::editor::key_bindings());
            cx.global_mut::<crate::settings::Settings>().set(
                "split-action".into(),
                crate::settings::OptionValue::Str("scratch".into()),
            );
        });
        let (ws, vcx) = cx.add_window_view(|_, cx| {
            let editor = cx.new(Editor::new);
            Workspace::new(editor, cx)
        });

        let pane0 = ws.update(vcx, |w, cx| {
            w.mark_config_loaded(cx);
            w.editor.update(cx, |e, cx| {
                e.new_buffer_menu_set_detected_agents_for_test(vec![(
                    crate::terminal_name::AiAgent::Claude,
                    "claude".to_string(),
                )]);
                e.new_empty_buffer(cx);
                e.selected_pane_for_test()
            })
        });
        ws.update_in(vcx, |w, window, cx| w.focus_editor(window, cx));
        vcx.run_until_parked();
        let _ = vcx.refresh();
        vcx.run_until_parked();

        let split_right_bounds = ws
            .read_with(vcx, |w, cx| {
                w.editor
                    .read(cx)
                    .split_button_bounds_for_test(pane0, SplitAxis::Horizontal)
            })
            .expect("Split Right button bounds recorded");

        // 1. Regular quick click on Split Right (down + immediate up before hold delay):
        //    does NOT open the menu; opens the default split buffer (`*scratch*`) in a new split.
        vcx.simulate_event(MouseDownEvent {
            position: split_right_bounds.center(),
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        vcx.simulate_event(gpui::MouseUpEvent {
            position: split_right_bounds.center(),
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
        });
        vcx.run_until_parked();
        let _ = vcx.refresh();
        vcx.run_until_parked();

        let (menu_open, active_name, pane_ids, pane1, tab_count) = ws.read_with(vcx, |w, cx| {
            let e = w.editor.read(cx);
            (
                e.new_buffer_menu_is_open(),
                e.buffer_name().to_string(),
                e.pane_ids_for_test(),
                e.selected_pane_for_test(),
                e.workspace_tab_count_for_test(),
            )
        });
        assert!(!menu_open, "quick click on split button must not open menu");
        assert_eq!(active_name, "*scratch*");
        assert_eq!(pane_ids.len(), 2, "quick click should create a split pane");
        assert_ne!(pane1, pane0);
        assert_eq!(
            tab_count, 1,
            "splitting must stay in the same workspace tab"
        );

        // Verify horizontal split geometry: pane1 is to the right of pane0.
        let (b0, b1) = ws.read_with(vcx, |w, cx| {
            let e = w.editor.read(cx);
            (
                e.pane_card_bounds_for_test(pane0).unwrap(),
                e.pane_card_bounds_for_test(pane1).unwrap(),
            )
        });
        assert!(b1.left() >= b0.right() - px(1.));

        // 2. Press-and-hold on Split Down of pane1, release on the button -> menu stays open;
        //    clicking "Spreadsheet" (selectable_index 2) creates a vertical split with `[Spreadsheet]`.
        let split_down_bounds = ws
            .read_with(vcx, |w, cx| {
                w.editor
                    .read(cx)
                    .split_button_bounds_for_test(pane1, SplitAxis::Vertical)
            })
            .expect("Split Down button bounds recorded for pane1");

        vcx.simulate_event(MouseDownEvent {
            position: split_down_bounds.center(),
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        vcx.background_executor
            .advance_clock(NEW_TAB_HOLD_DELAY + Duration::from_millis(50));
        vcx.run_until_parked();
        let _ = vcx.refresh();
        vcx.run_until_parked();

        let (menu_open, target) = ws.read_with(vcx, |w, cx| {
            let e = w.editor.read(cx);
            (e.new_buffer_menu_is_open(), e.new_buffer_menu_target())
        });
        assert!(
            menu_open,
            "holding Split Down past threshold should open menu"
        );
        assert!(matches!(
            target,
            NewBufferMenuTarget::SplitPane {
                pane_id,
                axis: SplitAxis::Vertical,
                ..
            } if pane_id == pane1
        ));

        // Release right on the Split Down button keeps the menu open.
        vcx.simulate_event(gpui::MouseUpEvent {
            position: split_down_bounds.center(),
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
        });
        vcx.run_until_parked();
        assert!(
            ws.read_with(vcx, |w, cx| w.editor.read(cx).new_buffer_menu_is_open()),
            "releasing on the split button after hold should leave the menu open"
        );

        // Click "Spreadsheet" (selectable_index 2).
        let sheet_bounds = ws
            .read_with(vcx, |w, _| {
                w.new_buffer_menu_item_bounds.borrow().get(&2).copied()
            })
            .expect("Spreadsheet row bounds recorded");
        vcx.simulate_event(MouseDownEvent {
            position: sheet_bounds.center(),
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        vcx.run_until_parked();
        let _ = vcx.refresh();
        vcx.run_until_parked();

        let (menu_open, active_name, pane_ids, pane2, tab_count) = ws.read_with(vcx, |w, cx| {
            let e = w.editor.read(cx);
            (
                e.new_buffer_menu_is_open(),
                e.buffer_name().to_string(),
                e.pane_ids_for_test(),
                e.selected_pane_for_test(),
                e.workspace_tab_count_for_test(),
            )
        });
        assert!(!menu_open);
        assert_eq!(active_name, "[Spreadsheet]");
        assert_eq!(pane_ids.len(), 3);
        assert_eq!(tab_count, 1);
        let (b1_after, b2) = ws.read_with(vcx, |w, cx| {
            let e = w.editor.read(cx);
            (
                e.pane_card_bounds_for_test(pane1).unwrap(),
                e.pane_card_bounds_for_test(pane2).unwrap(),
            )
        });
        assert!(
            b2.top() >= b1_after.bottom() - px(1.),
            "Split Down menu selection should open below the source pane"
        );

        // 3. Press-hold-drag-release onto "Writer" (selectable_index 3) from Split Right of pane2.
        let split_right_pane2 = ws
            .read_with(vcx, |w, cx| {
                w.editor
                    .read(cx)
                    .split_button_bounds_for_test(pane2, SplitAxis::Horizontal)
            })
            .expect("Split Right button bounds recorded for pane2");
        vcx.simulate_event(MouseDownEvent {
            position: split_right_pane2.center(),
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        vcx.background_executor
            .advance_clock(NEW_TAB_HOLD_DELAY + Duration::from_millis(50));
        vcx.run_until_parked();
        let _ = vcx.refresh();
        vcx.run_until_parked();

        let writer_bounds = ws
            .read_with(vcx, |w, _| {
                w.new_buffer_menu_item_bounds.borrow().get(&3).copied()
            })
            .expect("Writer row bounds recorded");
        vcx.simulate_event(gpui::MouseUpEvent {
            position: writer_bounds.center(),
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
        });
        vcx.run_until_parked();
        let _ = vcx.refresh();
        vcx.run_until_parked();

        let (menu_open, active_name, pane_count, pane3) = ws.read_with(vcx, |w, cx| {
            let e = w.editor.read(cx);
            (
                e.new_buffer_menu_is_open(),
                e.buffer_name().to_string(),
                e.pane_ids_for_test().len(),
                e.selected_pane_for_test(),
            )
        });
        assert!(!menu_open);
        assert_eq!(active_name, "untitled.md");
        assert_eq!(pane_count, 4);

        // 4. Press-and-hold, then drag off-menu and release -> dismisses without splitting.
        let split_right_pane3 = ws
            .read_with(vcx, |w, cx| {
                w.editor
                    .read(cx)
                    .split_button_bounds_for_test(pane3, SplitAxis::Horizontal)
            })
            .expect("Split Right button bounds recorded for pane3");
        vcx.simulate_event(MouseDownEvent {
            position: split_right_pane3.center(),
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        vcx.background_executor
            .advance_clock(NEW_TAB_HOLD_DELAY + Duration::from_millis(50));
        vcx.run_until_parked();
        let _ = vcx.refresh();
        vcx.run_until_parked();
        assert!(ws.read_with(vcx, |w, cx| w.editor.read(cx).new_buffer_menu_is_open()));

        vcx.simulate_event(gpui::MouseUpEvent {
            position: point(px(30.), px(200.)),
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
        });
        vcx.run_until_parked();
        let (menu_open, pane_count) = ws.read_with(vcx, |w, cx| {
            let e = w.editor.read(cx);
            (e.new_buffer_menu_is_open(), e.pane_ids_for_test().len())
        });
        assert!(
            !menu_open,
            "releasing off-menu after hold should dismiss it"
        );
        assert_eq!(pane_count, 4, "dismissed menu must not create a split");

        // 5. Press down on split button, drag off BEFORE hold threshold, release ->
        //    cancels pending timer without splitting or opening the menu.
        vcx.simulate_event(MouseDownEvent {
            position: split_right_pane3.center(),
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        vcx.simulate_event(gpui::MouseUpEvent {
            position: point(px(30.), px(200.)),
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
        });
        vcx.background_executor
            .advance_clock(NEW_TAB_HOLD_DELAY + Duration::from_millis(50));
        vcx.run_until_parked();
        let (menu_open, pane_count) = ws.read_with(vcx, |w, cx| {
            let e = w.editor.read(cx);
            (e.new_buffer_menu_is_open(), e.pane_ids_for_test().len())
        });
        assert!(
            !menu_open,
            "releasing off-button before hold must cancel menu"
        );
        assert_eq!(
            pane_count, 4,
            "releasing off-button before hold must not split"
        );

        // 6. Right-click on Split Down opens the split dropdown; Escape dismisses it;
        //    right-click again + keyboard selection creates a split with the chosen type.
        let split_down_pane3 = ws
            .read_with(vcx, |w, cx| {
                w.editor
                    .read(cx)
                    .split_button_bounds_for_test(pane3, SplitAxis::Vertical)
            })
            .expect("Split Down button bounds recorded for pane3");
        vcx.simulate_event(MouseDownEvent {
            position: split_down_pane3.center(),
            modifiers: Modifiers::default(),
            button: MouseButton::Right,
            click_count: 1,
            first_mouse: false,
        });
        vcx.run_until_parked();
        assert!(ws.read_with(vcx, |w, cx| w.editor.read(cx).new_buffer_menu_is_open()));
        vcx.update(|window, cx| {
            window.dispatch_keystroke(gpui::Keystroke::parse("escape").unwrap(), cx);
        });
        vcx.run_until_parked();
        assert!(
            !ws.read_with(vcx, |w, cx| w.editor.read(cx).new_buffer_menu_is_open()),
            "Escape should close the split new-buffer dropdown"
        );
        assert_eq!(
            ws.read_with(vcx, |w, cx| w.editor.read(cx).pane_ids_for_test().len()),
            4
        );

        // Right-click again, then select "New Text Buffer" (index 0) via keyboard Enter.
        vcx.simulate_event(MouseDownEvent {
            position: split_down_pane3.center(),
            modifiers: Modifiers::default(),
            button: MouseButton::Right,
            click_count: 1,
            first_mouse: false,
        });
        vcx.run_until_parked();
        assert!(ws.read_with(vcx, |w, cx| w.editor.read(cx).new_buffer_menu_is_open()));
        vcx.update(|window, cx| {
            window.dispatch_keystroke(gpui::Keystroke::parse("down").unwrap(), cx);
            window.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx);
        });
        vcx.run_until_parked();
        let (menu_open, active_name, pane_count) = ws.read_with(vcx, |w, cx| {
            let e = w.editor.read(cx);
            (
                e.new_buffer_menu_is_open(),
                e.buffer_name().to_string(),
                e.pane_ids_for_test().len(),
            )
        });
        assert!(!menu_open);
        assert_eq!(active_name, "[No Name]<2>");
        assert_eq!(pane_count, 5);
    }
}
