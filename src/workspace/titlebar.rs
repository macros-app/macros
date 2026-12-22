//! Workspace title-bar dropdown triggers, backdrop, and menu rendering.

use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, SharedString, Styled, div, px,
};

use crate::editor::{
    TITLEBAR_DROPDOWN_ROW_HEIGHT, TITLEBAR_DROPDOWN_SEARCH_HEIGHT,
    TITLEBAR_DROPDOWN_SECTION_HEIGHT, TitlebarDropdownView,
};

use super::*;

impl Workspace {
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
        let pill_bg = theme.title_bar_pill_bg();
        let pill_border = theme.title_bar_pill_border();
        let dark = pill_bg.lightness < 0.5;
        let chevron_color = foreground.opacity(0.65);

        // Soft glass capsule gradient revealed on hover or while open: a subtle
        // top-to-bottom sheen paired with an inset glow around the rim that
        // fades into a deeper velvety center (matching native macOS pills).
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
                // Outer contact shadow separating the luminous rim from the bar.
                gpui::BoxShadow::new(px(0.), px(1.), gpui::black().opacity(0.35))
                    .blur_radius(px(3.)),
                // Soft inner glass glow fading inward from the entire capsule edge.
                gpui::BoxShadow::new(px(0.), px(0.), gpui::white().opacity(0.13))
                    .blur_radius(px(7.))
                    .inset(),
                // Crisp top-edge specular catchlight.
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
