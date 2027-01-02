//! Workspace overlay panels: transient popup, Helm picker, minibuffer, and status line.

use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, SharedString, Styled, div, px,
};

use super::*;

impl Workspace {
    /// Whether Helm and transient panels float over the live editor as frosted
    /// beveled cards. Only enabled when both `liquid-glass` and `buffer-bevel`
    /// are on; when `buffer-bevel` is off, both panels dock flush edge-to-edge
    /// with a flat 1px top hairline matching flat buffer panes.
    pub(super) fn floats_modal_over_editor(glass: bool, buffer_bevel: bool) -> bool {
        glass && buffer_bevel
    }

    /// The transient popup (magit-style command menu): a titled grid of
    /// key/label rows laid out as columns. Each row is clickable and dispatches
    /// the bound command via `Editor::transient_click`.
    pub(super) fn render_transient(
        &self,
        transient: crate::editor::TransientView,
        colors: Colors,
        window_active: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = cx.global::<Theme>();
        let panel_bg = theme.color("completion-bg", colors.background);
        let key_color = theme.color("magit-key", colors.prompt_color);
        let foreground = theme.foreground();
        let dim = colors.dim;
        // Build each column as a flex-col; lay the columns out in a row that
        // WRAPS — on a narrow window the columns flow onto additional rows
        // instead of running off the right edge. `gap_4` spaces both the
        // columns and the wrapped rows.
        let mut columns_row = div().flex().flex_row().flex_wrap().gap_4().px_2();
        for column in transient.columns {
            let mut col = div().flex().flex_col();
            if let Some(title) = column.title {
                col = col.child(div().text_color(dim).child(SharedString::from(title)));
            }
            for row in column.rows {
                let command = row.command.clone();
                col = col.child(
                    div()
                        .flex()
                        .flex_row()
                        .cursor(gpui::CursorStyle::PointingHand)
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(move |this, _ev, _window, cx| {
                                let command = command.clone();
                                this.editor
                                    .update(cx, |editor, cx| editor.transient_click(&command, cx));
                                cx.stop_propagation();
                            }),
                        )
                        .child(
                            div()
                                .text_color(key_color)
                                .min_w(px(48.))
                                .child(SharedString::from(row.key)),
                        )
                        .child(SharedString::from(row.label)),
                );
            }
            columns_row = columns_row.child(col);
        }
        // An empty title means no header row: the popup is just its columns.
        let header = (!transient.title.is_empty()).then(|| {
            div().text_color(dim).child(SharedString::from(format!(
                "{} — transient",
                transient.title
            )))
        });
        let settings = cx.global::<crate::settings::Settings>();
        let glass = settings.liquid_glass();
        let buffer_bevel = settings.buffer_bevel();
        let bevel_outer = theme.buffer_bevel_outer();
        let bevel_inner = theme.buffer_bevel_inner();
        let divider_color = theme.color("window-divider", bevel_outer);
        let dark = theme.title_bar_bg().lightness < 0.5;
        let card_bg = crate::glass::buffer_card_bg(panel_bg, glass);
        let box_el = div()
            .flex()
            .flex_col()
            .text_color(foreground)
            .text_size(px(13.))
            .children(header)
            .child(columns_row);
        if buffer_bevel {
            let card = if glass {
                crate::glass::floating_beveled_card(
                    box_el.px_3().py_2(),
                    panel_bg,
                    bevel_outer,
                    dark,
                    window_active,
                )
            } else {
                crate::glass::beveled_card(
                    box_el.px_3().py_2(),
                    card_bg,
                    bevel_outer,
                    bevel_inner,
                    dark,
                    window_active,
                    false,
                )
            };
            card.mx(px(6.)).mt(px(3.)).mb(px(6.)).into_any_element()
        } else {
            box_el
                .w_full()
                .px_2()
                .py_1()
                .border_t_1()
                .border_color(divider_color)
                .bg(card_bg)
                .into_any_element()
        }
    }

    /// How many rows (candidates and source headers) fit in the Helm panel for
    /// a window of `window_height`, so the list fills the panel.
    pub(super) fn helm_max_lines(
        window_height: f32,
        settings: &crate::settings::Settings,
    ) -> usize {
        let chrome_overhead = if settings.buffer_bevel() {
            // 3px top margin + 6px bottom margin + 4px double bevel borders + 4px bottom inner pad.
            17.0
        } else {
            // Flat 1px top hairline divider only.
            1.0
        };
        let panel = window_height * settings.helm_height() - chrome_overhead - HELM_PROMPT_HEIGHT;
        (panel / HELM_ROW_HEIGHT).floor().max(0.) as usize
    }

    /// The Helm selection panel: a fixed-height box with a prompt + live filter
    /// pattern on top, candidate rows beneath, and an optional preview pane on
    /// the right. Rows are clickable and run the default action. Renders using
    /// the same double-beveled card chrome as buffer panes when `buffer-bevel`
    /// is on, and flush edge-to-edge with a flat 1px hairline when off.
    pub(super) fn render_helm(
        &self,
        helm: crate::editor::HelmView,
        window_height: f32,
        colors: Colors,
        window_active: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = cx.global::<Theme>();
        let background = colors.background;
        let foreground = theme.foreground();
        let prompt_color = colors.prompt_color;
        let cursor_color = colors.cursor_color;
        let dim = colors.dim;
        let settings = cx.global::<crate::settings::Settings>();
        let helm_height = settings.helm_height();
        let buffer_bevel = settings.buffer_bevel();
        let panel_bg = theme.color("completion-bg", background);
        let selected_bg = theme.color("completion-selected-bg", theme.color("region", background));
        let selected_fg = theme.color("completion-selected-fg", theme.foreground());
        let bevel_outer = theme.buffer_bevel_outer();
        let bevel_inner = theme.buffer_bevel_inner();
        let divider_color = theme.color("window-divider", bevel_outer);
        let glass = settings.liquid_glass();
        let dark = theme.title_bar_bg().lightness < 0.5;
        let card_bg = crate::glass::buffer_card_bg(panel_bg, glass);
        let inner_bg = gpui::transparent_black();
        // Optional preview pane (right half) for the current selection.
        let preview_pane = helm.preview.map(|text| {
            div()
                .flex_1()
                .px_2()
                .py_1()
                .text_size(px(13.))
                .text_color(dim)
                .bg(inner_bg)
                .child(SharedString::from(text))
        });

        let mut content = div()
            .flex_1()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(inner_bg)
            .text_color(foreground)
            .text_size(px(13.))
            // Prompt + live filter pattern.
            .child(
                div()
                    .h(px(HELM_PROMPT_HEIGHT))
                    .flex_none()
                    .px_2()
                    .flex()
                    .flex_row()
                    .items_center()
                    .child(
                        // `flex()` bypasses `Div`'s inline-paragraph layout, whose
                        // Parley `Layout::width()` drops trailing whitespace and
                        // then soft-wraps the trailing space onto a second line.
                        div()
                            .flex()
                            .flex_none()
                            .whitespace_nowrap()
                            .text_color(prompt_color)
                            .child(SharedString::from(helm.prompt)),
                    )
                    // A long pattern (a deep file path) shrinks from the left
                    // with a leading "…", keeping its end and the cursor in view.
                    .child(
                        div()
                            .flex_initial()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis_start()
                            .child(SharedString::from(helm.pattern)),
                    )
                    .child(div().flex_none().w(px(2.)).h(px(15.)).bg(cursor_color)),
            );
        for row in helm.rows {
            // A leading "* " marks multi-selected candidates (C-SPC).
            let prefix = if row.marked { "* " } else { "  " };
            let text: SharedString = format!("{prefix}{}", row.text).into();
            // One line per candidate: an overlong one (a deep path) is cut from
            // the left, keeping the file name, instead of wrapping into the next row.
            let label = || {
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis_start()
                    .child(text.clone())
            };
            // A marginalia-style annotation, pushed to the right and dimmed.
            let annotation = row.annotation.clone();
            let with_annotation = |line: gpui::Div| match &annotation {
                Some(ann) if !ann.is_empty() => line
                    .flex()
                    .flex_row()
                    .justify_between()
                    .child(label())
                    .child(
                        div()
                            .flex_none()
                            .pl_4()
                            .text_color(dim)
                            .child(SharedString::from(ann.clone())),
                    ),
                _ => line.child(label()),
            };
            let line = if row.header {
                div()
                    .px_2()
                    .text_color(dim)
                    .child(SharedString::from(format!("— {} —", row.text)))
            } else if row.selected {
                with_annotation(
                    div()
                        .px_4()
                        .w_full()
                        .bg(selected_bg)
                        .text_color(selected_fg),
                )
            } else if row.marked {
                with_annotation(div().px_4().w_full().text_color(prompt_color))
            } else {
                with_annotation(div().px_4().w_full())
            };
            // Candidate rows are clickable: select and run the default action.
            let line = match row.index {
                Some(index) => line.cursor(gpui::CursorStyle::PointingHand).on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _ev, _window, cx| {
                        this.editor
                            .update(cx, |editor, cx| editor.helm_click(index, cx));
                        cx.stop_propagation();
                    }),
                ),
                None => line,
            };
            content = content.child(line.h(px(HELM_ROW_HEIGHT)).flex_none());
        }
        // Frame: when `buffer-bevel` is on, use the exact same double-beveled
        // card chrome as buffer panes (matching outer groove, inner catchlight,
        // top highlight, corner radii, shadow, and 6px gap below the buffer
        // card). When `buffer-bevel` is off, render flush edge-to-edge with a
        // 1px flat top hairline. Using an explicit pixel height avoids
        // `relative(...)` collapsing to a fraction of the wrapper div's auto
        // height when `overflow_hidden()` clips rows.
        let panel_px = (window_height * helm_height).round();
        if buffer_bevel {
            let card_h = (panel_px - 9.0).max(HELM_PROMPT_HEIGHT + HELM_ROW_HEIGHT);
            let body = div()
                .flex_1()
                .min_h_0()
                .pb(px(4.))
                .flex()
                .flex_row()
                .child(content)
                .children(preview_pane);
            let card = if glass {
                crate::glass::floating_beveled_card(
                    body,
                    panel_bg,
                    bevel_outer,
                    dark,
                    window_active,
                )
            } else {
                crate::glass::beveled_card(
                    body,
                    card_bg,
                    bevel_outer,
                    bevel_inner,
                    dark,
                    window_active,
                    false,
                )
            };
            card.h(px(card_h))
                .mx(px(6.))
                .mt(px(3.))
                .mb(px(6.))
                .into_any_element()
        } else {
            let box_h = panel_px.max(HELM_PROMPT_HEIGHT);
            div()
                .w_full()
                .h(px(box_h))
                .overflow_hidden()
                .border_t_1()
                .border_color(divider_color)
                .bg(card_bg)
                .flex()
                .flex_row()
                .child(content)
                .children(preview_pane)
                .into_any_element()
        }
    }

    /// The minibuffer: a fixed-height input row (prompt + split input + caret),
    /// with any trailing message wrapped onto its own echo row below so long
    /// text (e.g. completion hints) is readable instead of clipped.
    pub(super) fn render_minibuffer(
        &self,
        mb: crate::editor::MinibufferView,
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = cx.global::<Theme>();
        let foreground = theme.foreground();
        let prompt_color = colors.prompt_color;
        let cursor_color = colors.cursor_color;
        let dim = colors.dim;
        let settings = cx.global::<crate::settings::Settings>();
        let glass = settings.liquid_glass();
        let buffer_bevel = settings.buffer_bevel();
        let divider_color = theme.color("window-divider", theme.buffer_bevel_outer());
        let chrome_bg = if glass {
            gpui::transparent_black()
        } else {
            colors.mode_line_bg
        };
        // The input line (prompt + split input + caret) stays one fixed row;
        // any trailing message wraps onto its own echo row below it so long
        // text (e.g. completion hints) is readable instead of clipped.
        let input = div()
            .h(px(24.))
            .w_full()
            .px(px(8.))
            .flex()
            .flex_row()
            .items_center()
            .whitespace_nowrap()
            .overflow_hidden()
            .child(
                // `flex()` keeps the prompt on GPUI's `TextLayout` path instead of
                // `Div`'s inline-paragraph path: Parley's `Layout::width()` strips
                // trailing spaces, which both glued the caret to the prompt's `:`
                // and caused the trailing space to wrap onto a second line.
                div()
                    .flex()
                    .flex_none()
                    .text_color(prompt_color)
                    .child(mb.prompt),
            )
            .child(mb.before)
            // A thin caret between the two halves of the input.
            .child(div().flex_none().w(px(2.)).h(px(15.)).bg(cursor_color))
            .child(mb.after);
        let mut col = div()
            .w_full()
            .flex()
            .flex_col()
            .bg(chrome_bg)
            .text_color(foreground)
            .text_size(px(13.))
            .child(input);
        if !buffer_bevel {
            col = col.border_t_1().border_color(divider_color);
        }
        if !mb.message.is_empty() {
            col = col.child(echo_row(mb.message.into(), dim, chrome_bg));
        }
        col.into_any_element()
    }

    /// The default bottom region: when `mode-line` is enabled, a fixed-height
    /// mode line carrying the buffer/mode/diagnostic summary with the echo row
    /// below it; when `mode-line` is off (the default, since the mode line
    /// lives in each buffer's header), only the echo row is shown when there is
    /// a live status message to display (modal state lives in the mode line so
    /// switching to Insert/Visual never pops an echo bar over the bottom line).
    pub(super) fn render_status_line(
        &self,
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let settings = cx.global::<crate::settings::Settings>();
        let show_mode_line = settings.mode_line();
        let glass = settings.liquid_glass();
        let buffer_bevel = settings.buffer_bevel();
        let chrome_bg = if glass {
            gpui::transparent_black()
        } else {
            colors.mode_line_bg
        };
        let theme = cx.global::<Theme>();
        let divider_color = theme.color("window-divider", theme.buffer_bevel_outer());
        let foreground = theme.foreground();
        let editor = self.editor.read(cx);
        let message = editor.status.clone();

        if !show_mode_line {
            if message.is_empty() {
                return None;
            }
            let mut row = echo_row(message, foreground, chrome_bg);
            if !buffer_bevel {
                row = row.border_t_1().border_color(divider_color);
            }
            return Some(row.into_any_element());
        }

        // The mode-line content is defined in Scheme (`scheme/modeline.scm`) as an
        // ordered list of segments; the editor resolves it to left/right `(text,
        // face)` spans around `(ml-align-right)` against live state. We paint each
        // span as its own colored child so a segment can carry its own face (e.g.
        // the modal tag or git slot), falling back to the default mode-line foreground.
        let (left_segments, right_segments) = editor.mode_line_segments_aligned();
        // Mode line: fixed-height strip carrying buffer/mode/diagnostic summary.
        // The echo message (e.g. the LSP diagnostic at point) lives on its own
        // wrapping row below, Emacs-style, so it no longer fights the mode line
        // for space or bleeds off the window's right edge.
        let mut mode_line = div()
            .h(px(24.))
            .w_full()
            .px(px(8.))
            .flex()
            .flex_row()
            .items_center()
            .whitespace_nowrap()
            .overflow_hidden()
            .bg(chrome_bg)
            .text_color(colors.mode_line_fg)
            .text_size(px(13.));
        let render_span = |(text, face): (SharedString, Option<SharedString>)| {
            let color = face
                .as_ref()
                .map(|f| theme.color(f, colors.mode_line_fg))
                .unwrap_or(colors.mode_line_fg);
            let bold = face.as_ref().is_some_and(|f| theme.is_bold(f));
            div()
                .flex()
                .flex_none()
                .text_color(color)
                .when(bold, |d| d.font_weight(gpui::FontWeight::SEMIBOLD))
                .child(text)
        };
        for seg in left_segments {
            mode_line = mode_line.child(render_span(seg));
        }
        if !right_segments.is_empty() {
            mode_line = mode_line.child(div().flex_1().min_w(px(12.)));
            for seg in right_segments {
                mode_line = mode_line.child(render_span(seg));
            }
        }
        // The echo row is always present so the layout never shifts when a
        // pending-chord hint (or any status message) appears and clears. With
        // nothing pending we feed it a single space, which reserves exactly one
        // line of height instead of collapsing.
        let echo_text = if !message.is_empty() {
            message
        } else {
            SharedString::from(" ")
        };
        let mut col = div()
            .w_full()
            .flex()
            .flex_col()
            .child(mode_line)
            .child(echo_row(echo_text, foreground, chrome_bg));
        if !buffer_bevel {
            col = col.border_t_1().border_color(divider_color);
        }
        Some(col.into_any_element())
    }

    /// Click-outside backdrop behind the top close-confirmation sheet.
    pub(super) fn render_close_confirm_backdrop(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let dark = crate::glass::is_dark(cx.global::<Theme>().title_bar_bg());
        let scrim = gpui::black().opacity(if dark { 0.24 } else { 0.12 });
        gpui::deferred(
            div()
                .id("close-confirm-backdrop")
                .occlude()
                .absolute()
                .inset_0()
                .bg(scrim)
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _ev, _window, cx| {
                        this.editor
                            .update(cx, |editor, cx| editor.close_confirm_cancel(cx));
                        cx.stop_propagation();
                    }),
                )
                .on_mouse_down(
                    gpui::MouseButton::Right,
                    cx.listener(|this, _ev, _window, cx| {
                        this.editor
                            .update(cx, |editor, cx| editor.close_confirm_cancel(cx));
                        cx.stop_propagation();
                    }),
                ),
        )
        .priority(2)
        .into_any_element()
    }

    /// Top confirmation sheet anchored below the title bar when closing a
    /// modified buffer requires confirmation.
    pub(super) fn render_close_confirm_sheet(
        &self,
        sheet: crate::editor::CloseConfirmSheetView,
        top_offset: gpui::Pixels,
        colors: Colors,
        font: gpui::Font,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = cx.global::<Theme>();
        let settings = cx.global::<crate::settings::Settings>();
        let glass = settings.liquid_glass();
        let dark = crate::glass::is_dark(colors.mode_line_bg);
        let panel_bg = theme.color("completion-bg", colors.mode_line_bg);
        let foreground = theme.foreground();
        let dim = colors.dim;
        let selected_bg = theme.color("completion-selected-bg", theme.color("region", panel_bg));
        let selected_fg = theme.color("completion-selected-fg", foreground);
        let danger_color = theme.color("error", gpui::hsla(0.0, 0.72, 0.62, 1.0));
        let warning_color = theme.color("warning", colors.prompt_color);
        let hairline = dim.opacity(if dark { 0.24 } else { 0.20 });
        let keycap_bg = dim.opacity(if dark { 0.16 } else { 0.12 });
        let row_hover_bg = if glass {
            crate::glass::interactive_row_hover_bg(dim, dark)
        } else {
            dim.opacity(0.14).into()
        };

        // 1. Prompt header with unsaved dot + title/subtitle.
        let header = div()
            .w_full()
            .px(px(14.))
            .py(px(11.))
            .border_b_1()
            .border_color(hairline)
            .flex()
            .flex_row()
            .items_start()
            .gap(px(10.))
            .child(
                div()
                    .mt(px(5.))
                    .flex_none()
                    .size(px(8.))
                    .rounded_full()
                    .bg(warning_color),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(foreground)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(SharedString::from(sheet.title)),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(dim)
                            .child(SharedString::from(sheet.subtitle)),
                    ),
            );

        // 2. Selectable action rows.
        let mut list = div().w_full().p(px(6.)).flex().flex_col().gap(px(2.));

        for (idx, item) in sheet.items.into_iter().enumerate() {
            let action = item.action;
            let icon_path = match action {
                crate::editor::CloseConfirmAction::SaveAndClose => "icons/file-text.svg",
                crate::editor::CloseConfirmAction::DiscardAndClose => "icons/x.svg",
                crate::editor::CloseConfirmAction::Cancel => "icons/rotate-cw.svg",
            };
            let label_color = if item.selected {
                selected_fg
            } else if item.destructive {
                danger_color
            } else {
                foreground
            };
            let icon_color = if item.selected {
                selected_fg
            } else if item.destructive {
                danger_color
            } else if action == crate::editor::CloseConfirmAction::SaveAndClose {
                colors.prompt_color
            } else {
                dim
            };
            let desc_color = if item.selected {
                selected_fg.opacity(0.78)
            } else {
                dim
            };
            let badge_bg = if item.selected {
                selected_fg.opacity(0.16)
            } else {
                keycap_bg
            };
            let badge_fg = if item.selected { selected_fg } else { dim };

            let mut row = div()
                .id(("close-confirm-item", idx))
                .w_full()
                .px(px(10.))
                .py(px(7.))
                .rounded(px(7.))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .cursor(gpui::CursorStyle::PointingHand)
                .on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(move |this, _ev, _window, cx| {
                        this.editor
                            .update(cx, |editor, cx| editor.close_confirm_pick(action, cx));
                        cx.stop_propagation();
                    }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(9.))
                        .child(
                            gpui::svg()
                                .path(icon_path)
                                .size(px(14.))
                                .flex_none()
                                .text_color(icon_color),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(1.))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(gpui::FontWeight::MEDIUM)
                                        .text_color(label_color)
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(SharedString::from(item.label)),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(desc_color)
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(SharedString::from(item.description)),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(px(4.))
                        .bg(badge_bg)
                        .text_size(px(10.5))
                        .text_color(badge_fg)
                        .child(if item.selected {
                            SharedString::from("↵")
                        } else {
                            SharedString::from(item.shortcut)
                        }),
                );

            if item.selected {
                row = row.bg(selected_bg);
            } else {
                row = row.hover(move |s| s.bg(row_hover_bg));
            }
            list = list.child(row);
        }

        let body = div()
            .w_full()
            .flex()
            .flex_col()
            .font(font)
            .on_scroll_wheel(|_ev, _window, cx| cx.stop_propagation())
            .on_mouse_down(gpui::MouseButton::Left, |_ev, _window, cx| {
                cx.stop_propagation();
            })
            .child(header)
            .child(list);

        let card = if glass {
            crate::glass::floating_glass_panel(body, panel_bg, px(12.), dark)
        } else {
            div()
                .flex()
                .flex_col()
                .bg(panel_bg)
                .border_1()
                .border_color(dim.opacity(0.35))
                .rounded(px(11.))
                .shadow_lg()
                .overflow_hidden()
                .child(body)
        };

        gpui::deferred(
            div()
                .absolute()
                .top(top_offset)
                .left_0()
                .right_0()
                .px(px(16.))
                .flex()
                .justify_center()
                .child(card.occlude().w(px(460.)).max_w_full()),
        )
        .priority(3)
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::OptionValue;

    #[test]
    fn helm_max_lines_ignores_bevel_and_glass_margins_when_bevel_is_off() {
        let mut s = crate::settings::Settings::default();
        assert!(!s.buffer_bevel());
        let expected =
            ((800.0 * 0.5 - 1.0 - HELM_PROMPT_HEIGHT) / HELM_ROW_HEIGHT).floor() as usize;

        // With `buffer-bevel` off, flat 1px top divider applies regardless of
        // `liquid-glass` or `helm-bevel-*` edge widths.
        s.set("liquid-glass".to_string(), OptionValue::Bool(true));
        s.set("helm-bevel-top".to_string(), OptionValue::Float(20.0));
        s.set("helm-bevel-bottom".to_string(), OptionValue::Float(20.0));
        assert_eq!(Workspace::helm_max_lines(800.0, &s), expected);

        s.set("liquid-glass".to_string(), OptionValue::Bool(false));
        assert_eq!(Workspace::helm_max_lines(800.0, &s), expected);
    }

    #[test]
    fn helm_max_lines_applies_beveled_card_overhead_when_bevel_is_on() {
        let mut s = crate::settings::Settings::default();
        s.set("buffer-bevel".to_string(), OptionValue::Bool(true));
        assert!(s.buffer_bevel());
        let expected =
            ((800.0 * 0.5 - 17.0 - HELM_PROMPT_HEIGHT) / HELM_ROW_HEIGHT).floor() as usize;

        s.set("liquid-glass".to_string(), OptionValue::Bool(true));
        assert_eq!(Workspace::helm_max_lines(800.0, &s), expected);

        s.set("liquid-glass".to_string(), OptionValue::Bool(false));
        assert_eq!(Workspace::helm_max_lines(800.0, &s), expected);
    }

    #[test]
    fn modal_panels_only_float_when_both_glass_and_bevel_are_enabled() {
        assert!(!Workspace::floats_modal_over_editor(false, false));
        assert!(!Workspace::floats_modal_over_editor(true, false));
        assert!(!Workspace::floats_modal_over_editor(false, true));
        assert!(Workspace::floats_modal_over_editor(true, true));
    }

    #[gpui::test]
    fn helm_and_transient_render_across_bevel_and_glass_combinations(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::AppContext as _;

        crate::editor::test_context(cx);
        let (ws, vcx) = cx.add_window_view(|_, cx| {
            let editor = cx.new(crate::editor::Editor::new);
            Workspace::new(editor, cx)
        });
        vcx.run_until_parked();
        let editor = ws.read_with(vcx, |w, _| w.editor());

        // Open Helm and cycle through all (liquid-glass, buffer-bevel) combinations.
        editor.update(vcx, |ed, cx| {
            ed.run_script_blocking(
                r#"(helm (list (list "M-x" (list "alpha" "beta") 'keyboard-quit)))"#,
                cx,
            );
        });
        assert!(editor.read_with(vcx, |ed, _| ed.helm_view(10).is_some()));
        for (glass, bevel) in [(true, false), (false, false), (true, true), (false, true)] {
            vcx.update(|_, cx| {
                let s = cx.global_mut::<crate::settings::Settings>();
                s.set("liquid-glass".into(), OptionValue::Bool(glass));
                s.set("buffer-bevel".into(), OptionValue::Bool(bevel));
            });
            vcx.refresh().unwrap();
            vcx.run_until_parked();
        }

        // Switch to a transient popup and cycle through all combinations too.
        editor.update(vcx, |ed, cx| {
            ed.run_script_blocking(
                r#"(transient "Test" (list (list "Actions" (list "a" "Do thing" 'keyboard-quit))))"#,
                cx,
            );
        });
        assert!(editor.read_with(vcx, |ed, _| ed.transient_view().is_some()));
        for (glass, bevel) in [(true, false), (false, false), (true, true), (false, true)] {
            vcx.update(|_, cx| {
                let s = cx.global_mut::<crate::settings::Settings>();
                s.set("liquid-glass".into(), OptionValue::Bool(glass));
                s.set("buffer-bevel".into(), OptionValue::Bool(bevel));
            });
            vcx.refresh().unwrap();
            vcx.run_until_parked();
        }
    }

    #[gpui::test]
    fn evil_and_helix_modes_do_not_show_bottom_echo_bar_when_mode_line_is_top(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::AppContext as _;

        crate::editor::test_context(cx);
        let (ws, vcx) = cx.add_window_view(|_, cx| {
            let editor = cx.new(crate::editor::Editor::new);
            Workspace::new(editor, cx)
        });
        vcx.run_until_parked();
        let editor = ws.read_with(vcx, |w, _| w.editor());
        editor.update(vcx, |ed, cx| {
            for src in crate::runtime::startup_scripts() {
                ed.run_script_blocking(src, cx);
            }
            ed.status = SharedString::default();
        });

        let has_bottom_status =
            |ws: &gpui::Entity<Workspace>, vcx: &mut gpui::VisualTestContext| {
                ws.update(vcx, |w, cx| {
                    let theme = cx.global::<Theme>();
                    let bg = theme.background();
                    let colors = Colors {
                        background: bg,
                        mode_line_bg: theme.color("mode-line-bg", bg),
                        mode_line_fg: theme.color("mode-line-fg", theme.foreground()),
                        prompt_color: theme.color("minibuffer-prompt", theme.foreground()),
                        cursor_color: theme.color("cursor", theme.foreground()),
                        dim: theme.color("dim", theme.foreground()),
                    };
                    w.render_status_line(colors, cx).is_some()
                })
            };

        // Default mode-line-position is "top": entering Evil Normal, Insert,
        // or Visual must not spawn the bottom echo bar.
        editor.update(vcx, |ed, cx| {
            ed.run_script_blocking("(evil-mode)", cx);
            ed.status = SharedString::default();
        });
        assert!(!has_bottom_status(&ws, vcx));

        editor.update(vcx, |ed, cx| {
            ed.run_script_blocking("(evil-insert-state)", cx);
        });
        assert!(!has_bottom_status(&ws, vcx));

        editor.update(vcx, |ed, cx| {
            ed.run_script_blocking("(evil-visual-state)", cx);
        });
        assert!(!has_bottom_status(&ws, vcx));

        // Same for Helix Normal, Select (`v`), and Insert.
        editor.update(vcx, |ed, cx| {
            ed.run_script_blocking("(helix-mode)", cx);
            ed.status = SharedString::default();
        });
        assert!(!has_bottom_status(&ws, vcx));

        editor.update(vcx, |ed, cx| {
            ed.run_script_blocking("(helix-toggle-extend)", cx);
        });
        assert!(!has_bottom_status(&ws, vcx));

        // An actual status message still appears in the echo bar.
        editor.update(vcx, |ed, cx| {
            ed.status = SharedString::from("Wrote file");
            cx.notify();
        });
        assert!(has_bottom_status(&ws, vcx));
    }

    #[gpui::test]
    fn close_confirm_sheet_renders_navigates_and_saves_or_discards(cx: &mut gpui::TestAppContext) {
        crate::editor::test_context(cx);
        let tmp =
            std::env::temp_dir().join(format!("macros-close-confirm-sheet-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let file = tmp.join("draft.txt");
        std::fs::write(&file, "original\n").unwrap();

        let (ws, vcx) = cx.add_window_view(|_, cx| {
            cx.bind_keys(crate::editor::key_bindings());
            let editor = cx.new(Editor::new);
            Workspace::new(editor, cx)
        });
        let editor = ws.read_with(vcx, |w, _| w.editor.clone());
        editor.update(vcx, |ed, cx| ed.mark_config_loaded(cx));
        let focus = editor.read_with(vcx, |e, _| e.focus_handle.clone());
        vcx.update(|window, cx| window.focus(&focus, cx));
        ws.update(vcx, |w, cx| {
            w.visit_files(std::slice::from_ref(&file), cx);
        });
        vcx.run_until_parked();

        // Modify the buffer and trigger close -> opens top confirmation sheet.
        editor.update(vcx, |ed, cx| {
            ed.run_menu_command(crate::script::EditorCommand::Insert("edited ".into()), cx);
            ed.run_menu_command(crate::script::EditorCommand::KillBuffer, cx);
        });
        let _ = vcx.refresh();

        let sheet = editor
            .read_with(vcx, |ed, _| ed.close_confirm_sheet_view())
            .expect("closing a modified file should open the top confirmation sheet");
        assert!(sheet.title.contains("draft.txt"));
        assert_eq!(sheet.items.len(), 3);
        assert_eq!(
            sheet.items[0].action,
            crate::editor::CloseConfirmAction::SaveAndClose
        );
        assert!(sheet.items[0].selected);

        // Down / Up move selection through the action rows.
        vcx.simulate_keystrokes("down");
        let after_down = editor
            .read_with(vcx, |ed, _| ed.close_confirm_sheet_view())
            .unwrap();
        assert!(after_down.items[1].selected);
        vcx.simulate_keystrokes("up");
        let after_up = editor
            .read_with(vcx, |ed, _| ed.close_confirm_sheet_view())
            .unwrap();
        assert!(after_up.items[0].selected);

        // Render in both liquid-glass and flat modes without panicking.
        for glass in [true, false] {
            vcx.update(|_, cx| {
                cx.update_global::<crate::settings::Settings, _>(|s, _| {
                    s.set("liquid-glass".into(), OptionValue::Bool(glass));
                });
            });
            let _ = vcx.refresh();
        }

        // Escape cancels and keeps the modified buffer open (even in pure Emacs mode).
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert!(editor.read_with(vcx, |ed, _| ed.close_confirm_sheet_view().is_none()));
        assert!(editor.read_with(vcx, |ed, _| {
            ed.titlebar_tabs().iter().any(|t| t.label == "draft.txt")
        }));

        // Re-open and press "d" shortcut -> immediately discards and closes.
        editor.update(vcx, |ed, cx| {
            ed.run_menu_command(crate::script::EditorCommand::KillBuffer, cx);
        });
        vcx.simulate_keystrokes("d");
        vcx.run_until_parked();
        assert!(editor.read_with(vcx, |ed, _| ed.close_confirm_sheet_view().is_none()));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "original\n");

        // Re-open the file, edit it, trigger close, and hit Enter immediately -> SaveAndClose.
        ws.update(vcx, |w, cx| {
            w.visit_files(std::slice::from_ref(&file), cx);
        });
        vcx.run_until_parked();
        editor.update(vcx, |ed, cx| {
            ed.run_menu_command(crate::script::EditorCommand::Insert("saved ".into()), cx);
            ed.run_menu_command(crate::script::EditorCommand::KillBuffer, cx);
        });
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        assert!(editor.read_with(vcx, |ed, _| ed.close_confirm_sheet_view().is_none()));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "saved original\n");

        // Native window close (`should_close_window`) with unsaved changes also opens
        // the top confirmation sheet instead of the bottom minibuffer.
        ws.update(vcx, |w, cx| {
            w.visit_files(std::slice::from_ref(&file), cx);
        });
        vcx.run_until_parked();
        editor.update(vcx, |ed, cx| {
            ed.run_menu_command(crate::script::EditorCommand::Insert("dirty ".into()), cx);
        });
        let allow_close = ws.update(vcx, |w, cx| w.should_close_window(cx));
        assert!(!allow_close, "native close with unsaved edits must confirm");
        let _ = vcx.refresh();
        let quit_sheet = editor
            .read_with(vcx, |ed, _| ed.close_confirm_sheet_view())
            .expect("native close should open the top confirmation sheet");
        assert!(quit_sheet.title.contains("draft.txt"));
        assert_eq!(quit_sheet.items.len(), 3);
        assert_eq!(quit_sheet.items[0].label, "Save and Quit");
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert!(editor.read_with(vcx, |ed, _| ed.close_confirm_sheet_view().is_none()));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
