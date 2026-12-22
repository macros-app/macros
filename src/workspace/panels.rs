//! Workspace overlay panels: transient popup, Helm picker, minibuffer, and status line.

use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, SharedString, Styled, div, px,
};

use super::*;

impl Workspace {
    /// The transient popup (magit-style command menu): a titled grid of
    /// key/label rows laid out as columns. Each row is clickable and dispatches
    /// the bound command via `Editor::transient_click`.
    pub(super) fn render_transient(
        &self,
        transient: crate::editor::TransientView,
        colors: Colors,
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
        let glass = cx.global::<crate::settings::Settings>().liquid_glass();
        let dark = crate::glass::is_dark(panel_bg);
        let mut box_el = div()
            .flex()
            .flex_col()
            .text_color(foreground)
            .text_size(px(13.))
            .px_2()
            .py_1()
            .children(header)
            .child(columns_row);
        if glass {
            box_el = box_el
                .mx(px(6.))
                .mb(px(6.))
                .rounded(px(12.))
                .rounded_smoothing_ios()
                .backdrop_blur(crate::glass::OVERLAY_BLUR)
                .bg(crate::glass::floating_fill(panel_bg, true))
                .border_1()
                .border_color(crate::glass::floating_border(dark, dim.opacity(0.35), true))
                .shadow(crate::glass::floating_shadows(dark))
                .px_3()
                .py_2();
        } else {
            box_el = box_el.w_full().bg(panel_bg);
        }
        box_el.into_any_element()
    }

    /// How many rows (candidates and source headers) fit in the Helm panel for
    /// a window of `window_height`, so the list fills the panel.
    pub(super) fn helm_max_lines(
        window_height: f32,
        settings: &crate::settings::Settings,
    ) -> usize {
        let chrome_overhead = if settings.liquid_glass() {
            // 6px bottom margin + 2px top/bottom border + 4px bottom inner pad.
            12.0
        } else {
            settings.helm_bevel_top() + settings.helm_bevel_bottom()
        };
        let panel = window_height * settings.helm_height() - chrome_overhead - HELM_PROMPT_HEIGHT;
        (panel / HELM_ROW_HEIGHT).floor().max(0.) as usize
    }

    /// The Helm selection panel: a beveled, fixed-height box with a prompt +
    /// live filter pattern on top, candidate rows beneath, and an optional
    /// preview pane on the right. Rows are clickable and run the default action.
    pub(super) fn render_helm(
        &self,
        helm: crate::editor::HelmView,
        window_height: f32,
        colors: Colors,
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
        let helm_bevel_top = settings.helm_bevel_top();
        let helm_bevel_left = settings.helm_bevel_left();
        let helm_bevel_right = settings.helm_bevel_right();
        let helm_bevel_bottom = settings.helm_bevel_bottom();
        let panel_bg = theme.color("completion-bg", background);
        let selected_bg = theme.color("completion-selected-bg", theme.color("region", background));
        let selected_fg = theme.color("completion-selected-fg", theme.foreground());
        // Bevel: a light top/left edge and a dark bottom/right edge give the
        // panel a raised look. Set both faces to the panel bg for a flat one.
        let bevel_light = theme.color("helm-bevel-light", panel_bg);
        let bevel_shadow = theme.color("helm-bevel-shadow", panel_bg);
        let glass = settings.liquid_glass();
        let dark = crate::glass::is_dark(panel_bg);
        let inner_bg = if glass {
            gpui::transparent_black()
        } else {
            panel_bg
        };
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
        // Beveled frame: in Liquid Glass mode render as a floating frosted
        // glass card filling the full bottom portion (minus its 6px bottom
        // margin); otherwise keep the classic beveled edge strips. Using an
        // explicit pixel height avoids `relative(...)` collapsing to a fraction
        // of the wrapper div's auto height when `overflow_hidden()` clips rows.
        let panel_px = (window_height * helm_height).round();
        if glass {
            let card_h = (panel_px - 6.0).max(HELM_PROMPT_HEIGHT + HELM_ROW_HEIGHT);
            div()
                .h(px(card_h))
                .mx(px(6.))
                .mb(px(6.))
                .pb(px(4.))
                .rounded(px(12.))
                .rounded_smoothing_ios()
                .overflow_hidden()
                .backdrop_blur(crate::glass::OVERLAY_BLUR)
                .bg(crate::glass::floating_fill(panel_bg, true))
                .border_1()
                .border_color(crate::glass::floating_border(dark, bevel_light, true))
                .shadow(crate::glass::floating_shadows(dark))
                .flex()
                .flex_row()
                .child(content)
                .children(preview_pane)
                .into_any_element()
        } else {
            let box_h = panel_px.max(HELM_PROMPT_HEIGHT);
            div()
                .w_full()
                .h(px(box_h))
                .flex()
                .flex_col()
                // Fill the whole box so empty space below the rows is panel bg.
                .bg(panel_bg)
                .child(div().w_full().h(px(helm_bevel_top)).bg(bevel_light))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_1()
                        .child(div().w(px(helm_bevel_left)).bg(bevel_light))
                        .child(content)
                        .children(preview_pane)
                        .child(div().w(px(helm_bevel_right)).bg(bevel_shadow))
                        // The content row fills the panel; its bg shows under rows.
                        .bg(panel_bg),
                )
                .child(div().w_full().h(px(helm_bevel_bottom)).bg(bevel_shadow))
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
        let glass = cx.global::<crate::settings::Settings>().liquid_glass();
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
        if !mb.message.is_empty() {
            col = col.child(echo_row(mb.message.into(), dim, chrome_bg));
        }
        col.into_any_element()
    }

    /// The default bottom region: when `mode-line` is enabled, a fixed-height
    /// mode line carrying the buffer/mode/diagnostic summary with the echo row
    /// below it; when `mode-line` is off (the default, since the mode line
    /// lives in each buffer's header), only the echo row is shown when there is
    /// a live status message or Evil mode indicator to display.
    pub(super) fn render_status_line(
        &self,
        colors: Colors,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let settings = cx.global::<crate::settings::Settings>();
        let show_mode_line = settings.mode_line();
        let glass = settings.liquid_glass();
        let chrome_bg = if glass {
            gpui::transparent_black()
        } else {
            colors.mode_line_bg
        };
        let theme = cx.global::<Theme>();
        let foreground = theme.foreground();
        let editor = self.editor.read(cx);
        let message = editor.status.clone();
        let evil_mode = editor.evil_mode_name();

        if !show_mode_line {
            let echo_text = if !message.is_empty() {
                message
            } else {
                SharedString::from(evil_mode?)
            };
            return Some(echo_row(echo_text, foreground, chrome_bg).into_any_element());
        }

        // The mode-line content is defined in Scheme (`scheme/modeline.scm`) as an
        // ordered list of segments; the editor resolves it to `(text, face)` spans
        // against live state. We paint each span as its own colored child so a
        // segment can carry its own face (e.g. the git slot), falling back to the
        // default mode-line foreground.
        let segments = editor.mode_line_segments();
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
        for (text, face) in segments {
            let color = face
                .as_ref()
                .map(|f| theme.color(f, colors.mode_line_fg))
                .unwrap_or(colors.mode_line_fg);
            mode_line = mode_line.child(div().flex().flex_none().text_color(color).child(text));
        }
        // The echo row is always present so the layout never shifts when a
        // pending-chord hint (or any status message) appears and clears. A live
        // status message wins; otherwise we fall back to the evil mode name
        // (Normal/Visual/Insert...) so the bar doubles as the modal indicator.
        // With evil disabled and nothing pending we feed it a single space,
        // which reserves exactly one line of height instead of collapsing.
        let echo_text = if !message.is_empty() {
            message
        } else if let Some(name) = evil_mode {
            SharedString::from(name)
        } else {
            SharedString::from(" ")
        };
        let col = div()
            .w_full()
            .flex()
            .flex_col()
            .child(mode_line)
            .child(echo_row(echo_text, foreground, chrome_bg));
        Some(col.into_any_element())
    }
}
