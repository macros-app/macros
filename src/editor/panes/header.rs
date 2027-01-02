//! Pane title headers, drag-ghost previews, and split-tree layout rendering.

use gpui::ColorExt;

use super::super::*;

/// Delay before showing a hover tooltip on a header icon button.
pub(crate) const PANE_ICON_TOOLTIP_DELAY: Duration = Duration::from_millis(350);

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

pub(crate) fn pane_icon_tooltip(
    label: &'static str,
) -> impl Fn(&mut gpui::Window, &mut gpui::App) -> gpui::AnyView + 'static {
    pane_text_tooltip(SharedString::from(label))
}

pub(crate) fn pane_text_tooltip(
    label: SharedString,
) -> impl Fn(&mut gpui::Window, &mut gpui::App) -> gpui::AnyView + 'static {
    move |_window, cx| {
        cx.new(|_| IconTooltip {
            text: label.clone(),
        })
        .into()
    }
}

#[derive(Clone, Copy)]
struct PaneHeaderStyle {
    pane_id: usize,
    pane_count: usize,
    foreground: gpui::Hsla,
    dark: bool,
    is_selected: bool,
    is_zoomed: bool,
    is_header_hovered: bool,
    minimal_header: bool,
    pane_dimmed: bool,
    tier: modeline::HeaderWidthTier,
    title_fg: gpui::Hsla,
    muted_fg: gpui::Hsla,
    subtle_sep_fg: gpui::Hsla,
    error_fg: gpui::Hsla,
    warning_fg: gpui::Hsla,
}

impl Editor {
    fn render_pane_header_item(
        &self,
        style: PaneHeaderStyle,
        theme: &Theme,
        side: &'static str,
        idx: usize,
        item: &modeline::HeaderItemKind,
    ) -> gpui::AnyElement {
        let PaneHeaderStyle {
            pane_id,
            dark,
            is_selected,
            title_fg,
            muted_fg,
            error_fg,
            warning_fg,
            ..
        } = style;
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
                let lsp_dot =
                    theme
                        .color("evil-insert", muted_fg)
                        .opacity(if dark { 0.75 } else { 0.80 });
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
    }

    fn render_pane_header_left(
        &self,
        style: PaneHeaderStyle,
        pane_icon: crate::tab_icons::TabIcon,
        left_elements: Vec<gpui::AnyElement>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let PaneHeaderStyle {
            pane_id,
            pane_count,
            foreground,
            dark,
            is_zoomed,
            minimal_header,
            pane_dimmed,
            ..
        } = style;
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

            for item in left_elements {
                identity_row = identity_row.child(item);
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

        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_row()
            .items_center()
            .child(title_pill)
    }

    fn render_pane_header_actions(
        &self,
        style: PaneHeaderStyle,
        pane_doc: &Document,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let PaneHeaderStyle {
            pane_id,
            pane_count,
            foreground,
            dark,
            is_selected,
            is_zoomed,
            is_header_hovered,
            minimal_header,
            tier,
            ..
        } = style;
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
        actions.child(icon_btn(
            "pane-close",
            "icons/x.svg",
            "Close",
            icon_fg,
            false,
            true,
            Self::pane_header_close,
        ))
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

        let style = PaneHeaderStyle {
            pane_id,
            pane_count,
            foreground,
            dark,
            is_selected,
            is_zoomed,
            is_header_hovered,
            minimal_header,
            pane_dimmed,
            tier: header_layout.tier,
            title_fg: foreground.opacity(if is_selected { 0.94 } else { 0.58 }),
            muted_fg: foreground.opacity(if is_selected {
                if dark { 0.52 } else { 0.56 }
            } else if dark {
                0.34
            } else {
                0.38
            }),
            subtle_sep_fg: foreground.opacity(if dark { 0.16 } else { 0.14 }),
            error_fg: theme.color("diagnostic-error", foreground),
            warning_fg: theme.color("diagnostic-warning", foreground),
        };

        let (left_elements, meta_items) = {
            let theme = cx.global::<Theme>();
            let left_elements = if minimal_header {
                Vec::new()
            } else {
                header_layout
                    .left
                    .iter()
                    .enumerate()
                    .map(|(idx, item)| self.render_pane_header_item(style, theme, "l", idx, item))
                    .collect()
            };
            let meta_items = if minimal_header {
                Vec::new()
            } else {
                header_layout
                    .right
                    .iter()
                    .enumerate()
                    .map(|(idx, item)| self.render_pane_header_item(style, theme, "r", idx, item))
                    .collect()
            };
            (left_elements, meta_items)
        };

        let left_group = self.render_pane_header_left(style, pane_icon, left_elements, cx);
        let actions = self.render_pane_header_actions(style, pane_doc, cx);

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
            let theme = cx.global::<Theme>();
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
            right_group = right_group.child(meta_row).child(
                div()
                    .flex_none()
                    .w(px(1.))
                    .h(px(12.))
                    .bg(style.subtle_sep_fg),
            );
        }
        right_group = right_group.child(actions);

        header = header.child(right_group);

        header.into_any_element()
    }

    /// Floating ghost pill following the cursor while dragging a buffer title
    /// to move/split it onto another pane.
    pub(in crate::editor) fn render_pane_drag_ghost(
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
    pub(in crate::editor) fn render_active_layout(
        &self,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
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
    pub(in crate::editor) fn render_layout(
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
                    super::grid::element::GridElement {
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
}
