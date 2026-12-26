//! Workspace title-bar dropdown triggers, backdrop, and menu rendering.

use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, SharedString, Styled, div, px,
};

use crate::editor::{
    BUFFER_SWITCHER_FOOTER_ROW_HEIGHT, BUFFER_SWITCHER_GROUP_GAP, BUFFER_SWITCHER_HEADER_HEIGHT,
    BUFFER_SWITCHER_ROW_HEIGHT, BUFFER_SWITCHER_SEARCH_HEIGHT, BufferSwitcherHostStatus,
    BufferSwitcherView, TITLEBAR_DROPDOWN_ROW_HEIGHT, TITLEBAR_DROPDOWN_SEARCH_HEIGHT,
    TITLEBAR_DROPDOWN_SECTION_HEIGHT, TitlebarDropdownView,
};

use super::*;

impl Workspace {
    /// Shared glass capsule gradient and shadows for title-bar pill triggers.
    fn titlebar_pill_style(theme: &Theme) -> (gpui::Background, gpui::Hsla, Vec<gpui::BoxShadow>) {
        let pill_bg = theme.title_bar_pill_bg();
        let pill_border = theme.title_bar_pill_border();
        let dark = pill_bg.lightness < 0.5;
        let mut top = pill_bg;
        let mut bottom = pill_bg;
        if dark {
            top.lightness = (pill_bg.lightness + 0.025).min(1.0);
            bottom.lightness = (pill_bg.lightness - 0.015).max(0.0);
        } else {
            top.lightness = (pill_bg.lightness + 0.03).min(1.0);
            bottom.lightness = (pill_bg.lightness - 0.025).max(0.0);
        }
        let pill_fill = gpui::linear_gradient(
            180.,
            gpui::linear_color_stop(top, 0.),
            gpui::linear_color_stop(bottom, 1.),
        );
        let shadows = if dark {
            vec![
                gpui::BoxShadow::new(px(0.), px(1.), gpui::black().opacity(0.35))
                    .blur_radius(px(3.)),
                gpui::BoxShadow::new(px(0.), px(0.), gpui::white().opacity(0.13))
                    .blur_radius(px(7.))
                    .inset(),
                gpui::BoxShadow::new(px(0.), px(1.), gpui::white().opacity(0.11))
                    .blur_radius(px(1.))
                    .inset(),
            ]
        } else {
            vec![
                gpui::BoxShadow::new(px(0.), px(1.), gpui::black().opacity(0.08))
                    .blur_radius(px(3.)),
                gpui::BoxShadow::new(px(0.), px(0.), gpui::white().opacity(0.75))
                    .blur_radius(px(6.))
                    .inset(),
                gpui::BoxShadow::new(px(0.), px(1.), gpui::white().opacity(0.9))
                    .blur_radius(px(1.))
                    .inset(),
            ]
        };
        (pill_fill, pill_border, shadows)
    }

    /// The default title-bar buffer switcher pill: laptop or globe icon, active
    /// buffer name (plus host subtitle when viewing a remote multiplexer
    /// buffer), and a chevron. Clicking unfolds [`Self::render_buffer_switcher_menu`].
    pub(super) fn render_buffer_switcher_trigger(
        &self,
        view: &BufferSwitcherView,
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = cx.global::<Theme>();
        let foreground = theme.foreground();
        let resting_fg = foreground.opacity(0.9);
        let pill_bg = theme.title_bar_pill_bg();
        let icon_color = foreground.opacity(0.75);
        let chevron_color = foreground.opacity(0.65);
        let (pill_fill, pill_border, shadows) = Self::titlebar_pill_style(theme);
        let hover_shadows = shadows.clone();

        let icon_path = if view.trigger_remote {
            "icons/globe.svg"
        } else {
            "icons/laptop.svg"
        };
        let has_subtitle = view.trigger_subtitle.is_some();
        let label_block = if let Some(subtitle) = &view.trigger_subtitle {
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .max_w(px(210.))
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
                .min_w_0()
                .max_w(px(210.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(view.trigger_label.clone())
        };

        let mut trigger = div()
            .id("titlebar-buffer-switcher-trigger")
            .border_1()
            .border_color(pill_border.opacity(0.55))
            .bg(pill_bg.opacity(0.55))
            .hover(move |style| {
                style
                    .bg(pill_fill)
                    .border_color(pill_border)
                    .shadow(hover_shadows.clone())
                    .text_color(foreground)
            })
            .flex()
            .flex_row()
            .items_center()
            .gap(px(7.))
            .h(px(if has_subtitle { 30. } else { 28. }))
            .pl(px(10.))
            .pr(px(9.))
            .rounded_full()
            .text_size(px(12.5))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(resting_fg)
            .cursor(gpui::CursorStyle::PointingHand)
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _ev, _window, cx| {
                    this.open_app_menu = None;
                    this.editor
                        .update(cx, |editor, cx| editor.buffer_switcher_toggle(cx));
                    cx.stop_propagation();
                }),
            )
            .child(
                gpui::svg()
                    .path(icon_path)
                    .size(px(14.))
                    .flex_none()
                    .text_color(icon_color),
            )
            .child(label_block)
            .child(
                gpui::svg()
                    .path("icons/chevron-down.svg")
                    .size(px(12.))
                    .flex_none()
                    .text_color(chevron_color),
            );
        if view.open {
            trigger = trigger
                .bg(pill_fill)
                .border_color(pill_border)
                .shadow(shadows)
                .text_color(foreground);
        }
        trigger
    }

    /// The unfolded buffer switcher popover: filter input at top, scrollable
    /// host groups ("This Mac" / "This Computer" + remote multiplexer servers
    /// and their buffers), and pinned "New Buffer" / "Add Remote Host…" footer
    /// actions at the bottom.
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
        if glass {
            panel = panel
                .backdrop_blur(crate::glass::OVERLAY_BLUR)
                .bg(crate::glass::floating_fill(colors.mode_line_bg, true))
                .border_1()
                .border_color(crate::glass::floating_border(dark, hairline, true))
                .rounded(px(12.))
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
            for group in &view.groups {
                let header_icon = match group.status {
                    BufferSwitcherHostStatus::Local => "icons/laptop.svg",
                    _ => "icons/globe.svg",
                };
                let mut header = div()
                    .h(px(BUFFER_SWITCHER_HEADER_HEIGHT))
                    .flex_none()
                    .pt(px(4.))
                    .px_3()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_2()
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
                            .hover(move |style| style.bg(hover_bg))
                            .on_mouse_down(
                                gpui::MouseButton::Left,
                                cx.listener(move |this, _ev, _window, cx| {
                                    this.editor.update(cx, |editor, cx| {
                                        editor.buffer_switcher_activate(sel_idx, cx)
                                    });
                                    cx.stop_propagation();
                                }),
                            );
                        if row.active && is_selected {
                            item = item.bg(active_selected_bg);
                        } else if is_selected {
                            item = item.bg(hover_bg);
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
                panel = panel.child(list_col);
            }
        }

        // Pinned footer: New Buffer + Add Remote Host…
        let footer = div()
            .flex_none()
            .border_t_1()
            .border_color(hairline)
            .py_1()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("buffer-switcher-new-buffer")
                    .h(px(BUFFER_SWITCHER_FOOTER_ROW_HEIGHT))
                    .mx_1p5()
                    .px_2()
                    .rounded(px(6.))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .cursor(gpui::CursorStyle::PointingHand)
                    .hover(move |s| s.bg(hover_bg))
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _ev, _window, cx| {
                            this.editor
                                .update(cx, |editor, cx| editor.buffer_switcher_new_buffer(cx));
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        gpui::svg()
                            .path("icons/plus.svg")
                            .size(px(14.))
                            .flex_none()
                            .text_color(colors.dim),
                    )
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(SharedString::from("New Buffer")),
                    ),
            )
            .child(
                div()
                    .id("buffer-switcher-add-remote-host")
                    .h(px(BUFFER_SWITCHER_FOOTER_ROW_HEIGHT))
                    .mx_1p5()
                    .px_2()
                    .rounded(px(6.))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .cursor(gpui::CursorStyle::PointingHand)
                    .hover(move |s| s.bg(hover_bg))
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _ev, _window, cx| {
                            this.editor.update(cx, |editor, cx| {
                                editor.buffer_switcher_add_remote_host(cx)
                            });
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        gpui::svg()
                            .path("icons/globe.svg")
                            .size(px(14.))
                            .flex_none()
                            .text_color(colors.dim),
                    )
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(SharedString::from("Add Remote Host…")),
                    ),
            );
        panel = panel.child(footer);

        gpui::deferred(
            div()
                .occlude()
                .absolute()
                .top(TITLE_BAR_HEIGHT - px(2.))
                .left_0()
                .child(panel),
        )
        .priority(1)
        .into_any_element()
    }

    /// One title-bar dropdown trigger: the active item's name (else the
    /// dropdown's own) plus a chevron. Clicking toggles its menu (see
    /// [`Self::render_titlebar_dropdown_menu`]). The triggers sit in a row just
    /// right of the macOS traffic lights; like the update pill, the row floats
    /// above the draggable title layer and `occlude`s so a click never starts
    /// a window drag.
    pub(super) fn render_titlebar_dropdown_trigger(
        &self,
        index: usize,
        dropdown: &TitlebarDropdownView,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = cx.global::<Theme>();
        let foreground = theme.foreground();
        let resting_fg = foreground.opacity(0.85);
        let chevron_color = foreground.opacity(0.65);
        let (pill_fill, pill_border, shadows) = Self::titlebar_pill_style(theme);
        let hover_shadows = shadows.clone();
        let key = dropdown.key.clone();
        let mut trigger = div()
            .id(("titlebar-dropdown-trigger", index))
            // Keep the 1px border box reserved at rest so hovering never shifts
            // the label by a pixel.
            .border_1()
            .border_color(gpui::transparent_black())
            .hover(move |style| {
                style
                    .bg(pill_fill)
                    .border_color(pill_border)
                    .shadow(hover_shadows.clone())
                    .text_color(foreground)
            })
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .h(px(28.))
            .pl(px(12.))
            .pr(px(10.))
            .rounded_full()
            .text_size(px(12.5))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(resting_fg)
            .cursor(gpui::CursorStyle::PointingHand)
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(move |this, _ev, _window, cx| {
                    this.open_app_menu = None;
                    this.editor
                        .update(cx, |editor, cx| editor.titlebar_dropdown_toggle(&key, cx));
                    cx.stop_propagation();
                }),
            )
            .child(dropdown.trigger.clone())
            .child(
                gpui::svg()
                    .path("icons/chevron-down.svg")
                    .size(px(12.))
                    .text_color(chevron_color),
            );
        if dropdown.open {
            trigger = trigger
                .bg(pill_fill)
                .border_color(pill_border)
                .shadow(shadows)
                .text_color(foreground);
        }
        trigger
    }

    /// The full-window transparent backdrop behind an unfolded title-bar
    /// menu: folds it on any stray click. Rendered as the workspace root's
    /// last child so it covers the editor area.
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
            .into_any_element()
    }

    /// An unfolded title-bar menu: the search field over the item panel,
    /// anchored beneath its trigger and `deferred` so it paints above the
    /// editor area and the backdrop.
    pub(super) fn render_titlebar_dropdown_menu(
        &self,
        dropdown: &TitlebarDropdownView,
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = cx.global::<Theme>();
        let foreground = theme.foreground();
        // Menu chrome: a hairline border and a soft hover pill (both derived
        // from the theme's dim at reduced alpha) over the mode-line panel color.
        let mut hairline = colors.dim;
        hairline.alpha *= 0.4;
        let mut hover_bg = colors.dim;
        hover_bg.alpha = 0.15;

        // The search field: typed keys route here while the menu is open (the
        // key layer + IME, like Helm's filter). Rendered like the minibuffer —
        // the text split at the caret with a thin caret quad between the
        // halves. Each character is its own child so a click can land the
        // caret on it; the flex filler after the text catches clicks past the
        // end. Placeholder (caret first) when empty.
        // The caret: cursor color softened (a full-strength block reads too
        // heavy at this size) and blinking in step with the editor cursor.
        // When blinked off it keeps its 2px slot, just unpainted, so the text
        // doesn't jiggle.
        let mut caret_color = colors.cursor_color;
        caret_color.alpha *= 0.6;
        let caret_on = self.editor.read(cx).cursor_blink_visible();
        let caret = move || {
            let slot = div().flex_none().w(px(2.)).h(px(14.));
            if caret_on { slot.bg(caret_color) } else { slot }
        };
        let filter_chars: Vec<char> = dropdown.filter.chars().collect();
        let mut search_row = div()
            .h(px(TITLEBAR_DROPDOWN_SEARCH_HEIGHT))
            .flex_none()
            .px_3()
            .border_b_1()
            .border_color(hairline)
            .flex()
            .flex_row()
            .items_center()
            .cursor(gpui::CursorStyle::IBeam)
            .text_color(foreground);
        if filter_chars.is_empty() {
            search_row = search_row.child(caret()).child(
                div()
                    .text_color(colors.dim)
                    .child(dropdown.placeholder.clone()),
            );
        } else {
            for (char_index, ch) in filter_chars.iter().enumerate() {
                if char_index == dropdown.cursor {
                    search_row = search_row.child(caret());
                }
                let label: SharedString = ch.to_string().into();
                search_row = search_row.child(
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
            if dropdown.cursor >= filter_chars.len() {
                search_row = search_row.child(caret());
            }
            // Clicks in the blank space right of the text put the caret at the
            // end (the row itself is taller than this filler; height keeps it
            // clickable inside the centered flex row).
            search_row = search_row.child(div().flex_grow(1.).h(px(16.)).on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _ev, _window, cx| {
                    this.editor.update(cx, |editor, cx| {
                        editor.titlebar_dropdown_cursor_set(usize::MAX, cx)
                    });
                    cx.stop_propagation();
                }),
            ));
        }

        // Dim section label over the row list, per the reference design.
        let section_label = div()
            .h(px(TITLEBAR_DROPDOWN_SECTION_HEIGHT))
            .flex_none()
            .px_3()
            .pb(px(2.))
            .flex()
            .items_end()
            .text_size(px(10.))
            .text_color(colors.dim)
            .child(dropdown.section.clone());

        let mut panel = div()
            .flex()
            .flex_col()
            .pb_1()
            .min_w(px(220.))
            // Laid out inside the trigger's narrow slot: without nowrap, text
            // measures as wrapped (tall) but paints on one line, leaving gaps.
            .whitespace_nowrap()
            .overflow_hidden()
            .text_size(px(12.))
            .text_color(foreground)
            .on_scroll_wheel(|_ev, _window, cx| cx.stop_propagation());

        let glass = cx.global::<crate::settings::Settings>().liquid_glass();
        let dark = crate::glass::is_dark(colors.mode_line_bg);
        if glass {
            panel = panel
                .backdrop_blur(crate::glass::OVERLAY_BLUR)
                .bg(crate::glass::floating_fill(colors.mode_line_bg, true))
                .border_1()
                .border_color(crate::glass::floating_border(dark, hairline, true))
                .rounded(px(12.))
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
        panel = panel.child(search_row).child(section_label);

        let scrollable = dropdown.items.len() > dropdown.max_visible;
        if dropdown.items.is_empty() {
            panel = panel.child(
                div()
                    .px_3()
                    .py(px(3.))
                    .text_color(colors.dim)
                    .child(SharedString::from("No matches")),
            );
        } else {
            let mut rows_col = div().w_full().flex().flex_col().flex_none();
            if scrollable {
                rows_col = rows_col.pr(px(8.)).mt(px(-dropdown.scroll_offset));
            }
            for (row_index, (item_index, item)) in dropdown.items.iter().enumerate() {
                let active = !dropdown.active.is_empty() && *item == dropdown.active;
                let item_index = *item_index;
                let key = dropdown.key.clone();
                // Rows are inset (mx_1 + rounded) so the highlight reads as a pill
                // inside the panel; the keyboard-selected row is filled the same
                // way a hover is. The id makes the row stateful so gpui tracks its
                // hover state across frames.
                let mut row = div()
                    .id(row_index)
                    .h(px(TITLEBAR_DROPDOWN_ROW_HEIGHT))
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .mx_1()
                    .px_1p5()
                    .rounded_md()
                    .cursor(gpui::CursorStyle::PointingHand)
                    .hover(move |style| style.bg(hover_bg))
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |this, _ev, _window, cx| {
                            this.editor.update(cx, |editor, cx| {
                                editor.titlebar_dropdown_click(&key, item_index, cx)
                            });
                            cx.stop_propagation();
                        }),
                    )
                    .child(item.clone());
                if Some(row_index) == dropdown.selected {
                    row = row.bg(hover_bg);
                }
                if active {
                    row = row.child(
                        div()
                            .text_color(colors.prompt_color)
                            .text_size(px(11.))
                            .child(SharedString::from("✓")),
                    );
                }
                rows_col = rows_col.child(row);
            }
            if scrollable {
                let viewport_h = dropdown.max_visible as f32 * TITLEBAR_DROPDOWN_ROW_HEIGHT;
                let total_h = dropdown.items.len() as f32 * TITLEBAR_DROPDOWN_ROW_HEIGHT;
                let max_scroll = (total_h - viewport_h).max(1.0);
                let thumb_h = ((viewport_h / total_h) * viewport_h).clamp(20.0, viewport_h);
                let thumb_top = (dropdown.scroll_offset / max_scroll) * (viewport_h - thumb_h);
                let mut thumb_color = colors.dim;
                thumb_color.alpha = (thumb_color.alpha * 0.65).max(0.25);
                let scroll_key = dropdown.key.clone();
                let max_visible = dropdown.max_visible;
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
                                    ev.delta.pixel_delta(px(TITLEBAR_DROPDOWN_ROW_HEIGHT)).y,
                                );
                                this.editor.update(cx, |editor, cx| {
                                    editor.titlebar_dropdown_scroll(
                                        &scroll_key,
                                        delta_y,
                                        max_visible,
                                        cx,
                                    )
                                });
                                cx.stop_propagation();
                            },
                        ))
                        .child(rows_col)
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
                panel = panel.child(rows_col);
            }
        }
        gpui::deferred(
            div()
                .occlude()
                .absolute()
                .top(TITLE_BAR_HEIGHT - px(2.))
                .left_0()
                .child(panel),
        )
        .priority(1)
        .into_any_element()
    }
}
