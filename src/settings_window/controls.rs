//! Theme-derived palette and reusable GPUI controls for the Settings window.

use gpui::{
    AnyElement, App, Bounds, ColorExt, ContentMask, Context, Div, Element, ElementId, Entity,
    GlobalElementId, Hsla, InspectorElementId, IntoElement, LayoutId, PaintQuad, ParentElement,
    Pixels, Point, ShapedLine, SharedString, Style, Styled, TextAlign, TextRun, Window, deferred,
    div, point, prelude::*, px, relative, size,
};

use crate::element::LineX;
use crate::theme::Theme;

use super::{
    DropdownId, FieldId, SettingsWindow, TEXT_FIELD_CARET_W, TextFieldLayout,
    compute_text_field_scroll_x,
};

/// Derived UI palette computed from the active Macros [`Theme`] so the Settings
/// window adapts cleanly to dark, light, and custom user themes.
#[derive(Clone, Copy)]
pub(super) struct Palette {
    pub bg: Hsla,
    pub sidebar_bg: Hsla,
    pub card_bg: Hsla,
    pub control_bg: Hsla,
    pub hover_bg: Hsla,
    pub active_bg: Hsla,
    pub border: Hsla,
    pub fg: Hsla,
    pub fg_muted: Hsla,
    pub fg_dim: Hsla,
    pub accent: Hsla,
    pub accent_fg: Hsla,
    pub success: Hsla,
    pub warning: Hsla,
    pub danger: Hsla,
    pub dark: bool,
}

impl Palette {
    pub fn from_theme(theme: &Theme, glass: bool) -> Self {
        let base_bg = theme.background();
        let fg = theme.foreground();
        let dark = base_bg.lightness < 0.5;
        let dim = theme.color("dim", fg.opacity(0.6));
        let accent = theme.color(
            "minibuffer-prompt",
            theme.color("keyword", crate::theme::rgb(0x4c9aff)),
        );
        let success = theme.color("magit-label-new", crate::theme::rgb(0x3fb950));
        let warning = theme.color("diagnostic-warning", crate::theme::rgb(0xd29922));
        let danger = theme.color("diagnostic-error", crate::theme::rgb(0xf85149));

        let shift = |base: Hsla, delta: f32| {
            let mut c = base;
            c.lightness = (c.lightness + delta).clamp(0.0, 1.0);
            c
        };

        let raw_sidebar_bg = if dark {
            shift(base_bg, -0.025)
        } else {
            shift(base_bg, -0.03)
        };
        let bg = crate::glass::buffer_card_bg(base_bg, glass);
        let sidebar_bg = crate::glass::sidebar_bg(raw_sidebar_bg, glass);
        let card_bg = if dark {
            shift(base_bg, 0.035)
        } else {
            shift(base_bg, -0.015)
        };
        let control_bg = if dark {
            shift(base_bg, 0.065)
        } else {
            shift(base_bg, 0.03)
        };
        let hover_bg = if dark {
            gpui::white().opacity(0.08)
        } else {
            gpui::black().opacity(0.05)
        };
        let active_bg = if dark {
            gpui::white().opacity(0.12)
        } else {
            gpui::black().opacity(0.08)
        };
        let border = if dark {
            gpui::white().opacity(0.11)
        } else {
            gpui::black().opacity(0.12)
        };
        let accent_fg = if accent.lightness > 0.62 {
            crate::theme::rgb(0x111111)
        } else {
            gpui::white()
        };

        Self {
            bg,
            sidebar_bg,
            card_bg,
            control_bg,
            hover_bg,
            active_bg,
            border,
            fg,
            fg_muted: fg.opacity(0.76),
            fg_dim: dim.opacity(0.78),
            accent,
            accent_fg,
            success,
            warning,
            danger,
            dark,
        }
    }
}

/// A titled group of setting rows inside a clean, flat rounded card.
pub(super) fn section_card(
    p: &Palette,
    title: impl Into<SharedString>,
    rows: Vec<AnyElement>,
) -> Div {
    let mut card = div().mb(px(13.)).flex().flex_col().gap(px(4.)).child(
        div()
            .px(px(2.))
            .text_size(px(10.5))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(p.fg_muted)
            .child(title.into()),
    );

    let mut body = div()
        .rounded(px(7.))
        .border_1()
        .border_color(p.border)
        .bg(p.card_bg)
        .flex()
        .flex_col();

    let count = rows.len();
    for (i, row) in rows.into_iter().enumerate() {
        let mut wrap = div().px(px(11.)).py(px(7.));
        if i + 1 < count {
            wrap = wrap.border_b_1().border_color(p.border.opacity(0.65));
        }
        body = body.child(wrap.child(row));
    }

    card = card.child(body);
    card
}

/// One setting row: label + optional `init.scm` override pill + description on
/// the left, optional reset link + control widget on the right.
pub(super) fn setting_row(
    p: &Palette,
    label: impl Into<SharedString>,
    description: impl Into<SharedString>,
    overridden: bool,
    reset_btn: Option<AnyElement>,
    control: impl IntoElement,
) -> AnyElement {
    let label = label.into();
    let description = description.into();
    let mut title_row = div().flex().flex_row().items_center().gap(px(5.)).child(
        div()
            .text_size(px(12.))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(p.fg)
            .child(label),
    );
    if overridden {
        title_row = title_row.child(override_badge(p));
    }

    let left = div()
        .flex_1()
        .min_w_0()
        .pr(px(12.))
        .flex()
        .flex_col()
        .gap(px(1.))
        .child(title_row)
        .child(
            div()
                .text_size(px(10.5))
                .text_color(p.fg_dim)
                .child(if overridden {
                    SharedString::from(format!("{description} (overridden by init.scm on restart)"))
                } else {
                    description
                }),
        );

    let mut right = div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.));
    if let Some(reset) = reset_btn {
        right = right.child(reset);
    }
    right = right.child(control);

    div()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .child(left)
        .child(right)
        .into_any_element()
}

/// Rounded status pill shared across Settings tabs (`tinted` gives a soft
/// translucent background in `color`, otherwise uses neutral control chrome).
pub(super) fn status_pill(
    p: &Palette,
    label: impl Into<SharedString>,
    color: Hsla,
    tinted: bool,
) -> AnyElement {
    let (bg, border) = if tinted {
        (color.opacity(0.16), color.opacity(0.4))
    } else {
        (p.control_bg, p.border)
    };
    div()
        .px(px(6.))
        .py(px(1.))
        .rounded_full()
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(px(9.5))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(color)
        .child(label.into())
        .into_any_element()
}

/// Subtle pill indicating `init.scm` sets this option.
pub(super) fn override_badge(p: &Palette) -> impl IntoElement {
    status_pill(p, "init.scm", p.warning, true)
}

/// Small "Reset" link shown beside modified GUI settings.
pub(super) fn reset_button(
    p: &Palette,
    id: impl Into<SharedString>,
    on_click: impl Fn(&mut SettingsWindow, &mut Context<SettingsWindow>) + 'static,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    div()
        .id(id.into())
        .px(px(5.))
        .py(px(2.))
        .rounded(px(4.))
        .text_size(px(10.5))
        .text_color(p.fg_dim)
        .hover(|s| s.bg(p.hover_bg).text_color(p.fg))
        .cursor(gpui::CursorStyle::PointingHand)
        .on_click(cx.listener(move |this, _, _, cx| {
            on_click(this, cx);
        }))
        .child("Reset")
        .into_any_element()
}

/// Pill-shaped boolean toggle switch.
pub(super) fn toggle_switch(
    p: &Palette,
    id: impl Into<SharedString>,
    checked: bool,
    on_toggle: impl Fn(&mut SettingsWindow, bool, &mut Context<SettingsWindow>) + 'static,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let track_bg = if checked { p.accent } else { p.control_bg };
    let border_col = if checked { p.accent } else { p.border };
    let knob_bg = if checked { p.accent_fg } else { p.fg_muted };

    div()
        .id(id.into())
        .w(px(34.))
        .h(px(19.))
        .rounded_full()
        .bg(track_bg)
        .border_1()
        .border_color(border_col)
        .px(px(2.))
        .flex()
        .flex_row()
        .items_center()
        .when(checked, |d| d.justify_end())
        .when(!checked, |d| d.justify_start())
        .cursor(gpui::CursorStyle::PointingHand)
        .on_click(cx.listener(move |this, _, _, cx| {
            this.blur_active_field(cx);
            this.close_dropdown(cx);
            on_toggle(this, !checked, cx);
        }))
        .child(div().size(px(13.)).rounded_full().bg(knob_bg))
        .into_any_element()
}

/// Numeric `−  value  +` stepper control.
#[allow(clippy::too_many_arguments)]
pub(super) fn number_stepper(
    p: &Palette,
    id_prefix: &str,
    display_value: String,
    can_dec: bool,
    can_inc: bool,
    on_dec: impl Fn(&mut SettingsWindow, &mut Context<SettingsWindow>) + 'static,
    on_inc: impl Fn(&mut SettingsWindow, &mut Context<SettingsWindow>) + 'static,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let btn = |suffix: &'static str, enabled: bool| {
        div()
            .id(SharedString::from(format!("{id_prefix}-{suffix}")))
            .w(px(23.))
            .h(px(22.))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(12.))
            .when(enabled, |d| {
                d.text_color(p.fg)
                    .hover(|s| s.bg(p.hover_bg))
                    .cursor(gpui::CursorStyle::PointingHand)
            })
            .when(!enabled, |d| d.text_color(p.fg_dim.opacity(0.4)))
    };

    div()
        .h(px(24.))
        .rounded(px(5.))
        .bg(p.control_bg)
        .border_1()
        .border_color(p.border)
        .flex()
        .flex_row()
        .items_center()
        .overflow_hidden()
        .child(
            btn("dec", can_dec)
                .border_r_1()
                .border_color(p.border)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if can_dec {
                        this.blur_active_field(cx);
                        this.close_dropdown(cx);
                        on_dec(this, cx);
                    }
                }))
                .child("−"),
        )
        .child(
            div()
                .min_w(px(40.))
                .px(px(6.))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.5))
                .text_color(p.fg)
                .child(display_value),
        )
        .child(
            btn("inc", can_inc)
                .border_l_1()
                .border_color(p.border)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if can_inc {
                        this.blur_active_field(cx);
                        this.close_dropdown(cx);
                        on_inc(this, cx);
                    }
                }))
                .child("+"),
        )
        .into_any_element()
}

/// Option for [`dropdown`] and [`segmented_control`].
pub(super) struct DropdownItem {
    pub value: String,
    pub label: String,
}

/// Horizontal multi-option segmented control (e.g. `System | Light | Dark`).
pub(super) fn segmented_control(
    p: &Palette,
    id_prefix: &str,
    selected_value: &str,
    items: Vec<DropdownItem>,
    on_select: impl Fn(&mut SettingsWindow, String, &mut Context<SettingsWindow>) + Clone + 'static,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let mut row = div()
        .h(px(24.))
        .rounded(px(5.))
        .bg(p.control_bg)
        .border_1()
        .border_color(p.border)
        .p(px(2.))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(2.));

    for (idx, item) in items.into_iter().enumerate() {
        let selected = item.value == selected_value;
        let val = item.value;
        let cb = on_select.clone();
        row = row.child(
            div()
                .id(SharedString::from(format!("{id_prefix}-seg-{idx}")))
                .h_full()
                .px(px(9.))
                .rounded(px(3.5))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.5))
                .cursor(gpui::CursorStyle::PointingHand)
                .when(selected, |d| {
                    d.bg(p.accent)
                        .text_color(p.accent_fg)
                        .font_weight(gpui::FontWeight::MEDIUM)
                })
                .when(!selected, |d| {
                    d.text_color(p.fg_muted)
                        .hover(|s| s.bg(p.hover_bg).text_color(p.fg))
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.blur_active_field(cx);
                    this.close_dropdown(cx);
                    cb(this, val.clone(), cx);
                }))
                .child(item.label),
        );
    }

    row.into_any_element()
}

/// Dropdown trigger + deferred floating menu (with optional live search filter
/// for long lists like installed fonts).
#[allow(clippy::too_many_arguments)]
pub(super) fn dropdown(
    this: &SettingsWindow,
    p: &Palette,
    id: DropdownId,
    current_label: String,
    items: Vec<DropdownItem>,
    searchable: bool,
    width: f32,
    on_select: impl Fn(&mut SettingsWindow, String, &mut Context<SettingsWindow>) + Clone + 'static,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let is_open = this.open_dropdown.as_ref() == Some(&id);
    let trigger_border = if is_open { p.accent } else { p.border };
    let id_key = id.id_key();
    let toggle_id = id.clone();

    let trigger = div()
        .id(SharedString::from(format!(
            "settings-dropdown-trigger-{id_key}"
        )))
        .w(px(width))
        .h(px(24.))
        .px(px(8.))
        .rounded(px(5.))
        .bg(p.control_bg)
        .border_1()
        .border_color(trigger_border)
        .hover(|s| s.bg(p.hover_bg))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(5.))
        .cursor(gpui::CursorStyle::PointingHand)
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(move |this, _, _, cx| {
                this.toggle_dropdown(toggle_id.clone(), cx);
                cx.stop_propagation();
            }),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(11.5))
                .text_color(p.fg)
                .child(current_label.clone()),
        )
        .child(
            gpui::svg()
                .path("icons/chevron-down.svg")
                .size(px(11.))
                .text_color(p.fg_muted),
        );

    let mut slot = div().relative().child(trigger);

    if is_open {
        let filter_query = if searchable {
            this.fields
                .get(&FieldId::FontFilter)
                .map(|f| f.text.clone())
                .unwrap_or_default()
        } else {
            String::new()
        };
        let q_lower = filter_query.to_ascii_lowercase();
        let filtered: Vec<DropdownItem> = items
            .into_iter()
            .filter(|item| q_lower.is_empty() || item.label.to_ascii_lowercase().contains(&q_lower))
            .take(60)
            .collect();

        let glass = cx
            .try_global::<crate::settings::Settings>()
            .map(|s| s.liquid_glass())
            .unwrap_or(true);
        let mut panel_body = div()
            .w(px(width.max(190.)))
            .max_h(px(240.))
            .p(px(4.))
            .flex()
            .flex_col()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|_, _, _, cx| {
                    cx.stop_propagation();
                }),
            );

        if searchable {
            let filter_state = this
                .fields
                .get(&FieldId::FontFilter)
                .cloned()
                .unwrap_or_default();
            let filter_focused = this.active_field.as_ref() == Some(&FieldId::FontFilter);
            panel_body = panel_body.child(div().mb(px(4.)).child(render_text_box(
                p,
                FieldId::FontFilter,
                &filter_state,
                "Filter fonts…",
                filter_focused,
                this.caret_visible,
                None,
                cx,
            )));
        }

        let mut list = div()
            .id(SharedString::from(format!(
                "settings-dropdown-list-{id_key}"
            )))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(1.));

        if filtered.is_empty() {
            list = list.child(
                div()
                    .px(px(7.))
                    .py(px(5.))
                    .text_size(px(11.))
                    .text_color(p.fg_dim)
                    .child("No matches"),
            );
        } else {
            for (idx, item) in filtered.into_iter().enumerate() {
                let selected = item.label == current_label;
                let val = item.value;
                let cb = on_select.clone();
                list = list.child(
                    div()
                        .id(SharedString::from(format!(
                            "settings-dropdown-item-{id_key}-{idx}"
                        )))
                        .px(px(7.))
                        .py(px(4.5))
                        .rounded(px(4.))
                        .text_size(px(11.5))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .cursor(gpui::CursorStyle::PointingHand)
                        .when(selected, |d| {
                            d.bg(p.active_bg)
                                .text_color(p.fg)
                                .font_weight(gpui::FontWeight::MEDIUM)
                        })
                        .when(!selected, |d| {
                            d.text_color(p.fg_muted)
                                .hover(|s| s.bg(p.hover_bg).text_color(p.fg))
                        })
                        .on_mouse_down(
                            gpui::MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cb(this, val.clone(), cx);
                                this.close_dropdown(cx);
                                cx.stop_propagation();
                            }),
                        )
                        .child(item.label)
                        .when(selected, |d| {
                            d.child(div().text_size(px(11.)).text_color(p.accent).child("✓"))
                        }),
                );
            }
        }

        panel_body = panel_body.child(list);
        let panel = if glass {
            div().occlude().absolute().right_0().top(px(28.)).child(
                crate::glass::floating_glass_panel(panel_body, p.card_bg, px(8.), p.dark),
            )
        } else {
            let shadow = gpui::BoxShadow::new(
                px(0.),
                px(6.),
                gpui::black().opacity(if p.dark { 0.45 } else { 0.16 }),
            )
            .blur_radius(px(16.));
            panel_body
                .occlude()
                .absolute()
                .right_0()
                .top(px(28.))
                .rounded(px(7.))
                .border_1()
                .border_color(p.border)
                .bg(p.card_bg)
                .shadow(vec![shadow])
        };
        slot = slot.child(deferred(panel).priority(2));
    }

    slot.into_any_element()
}

/// Single-line editable text input box.
pub(super) fn text_input(
    this: &SettingsWindow,
    p: &Palette,
    id: FieldId,
    placeholder: impl Into<SharedString>,
    width: Option<f32>,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let focused = this.active_field.as_ref() == Some(&id);
    let state = this.fields.get(&id).cloned().unwrap_or_default();
    render_text_box_inner(
        p,
        id,
        &state,
        placeholder.into(),
        focused,
        this.caret_visible,
        false,
        width,
        cx,
    )
}

/// Single-line masked password input box (renders bullets instead of plaintext).
pub(super) fn password_input(
    this: &SettingsWindow,
    p: &Palette,
    id: FieldId,
    placeholder: impl Into<SharedString>,
    width: Option<f32>,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let focused = this.active_field.as_ref() == Some(&id);
    let state = this.fields.get(&id).cloned().unwrap_or_default();
    render_text_box_inner(
        p,
        id,
        &state,
        placeholder.into(),
        focused,
        this.caret_visible,
        true,
        width,
        cx,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_text_box(
    p: &Palette,
    id: FieldId,
    state: &super::TextFieldState,
    placeholder: impl Into<SharedString>,
    focused: bool,
    caret_visible: bool,
    width: Option<f32>,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    render_text_box_inner(
        p,
        id,
        state,
        placeholder,
        focused,
        caret_visible,
        false,
        width,
        cx,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_text_box_inner(
    p: &Palette,
    id: FieldId,
    state: &super::TextFieldState,
    placeholder: impl Into<SharedString>,
    focused: bool,
    caret_visible: bool,
    masked: bool,
    width: Option<f32>,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let border_col = if focused { p.accent } else { p.border };
    let display_text: String = if masked {
        "•".repeat(state.text.chars().count())
    } else {
        state.text.clone()
    };
    let field_el_id = SharedString::from(format!("settings-field-{}", id.id_key()));
    let focus_id = id.clone();

    let mut box_el = div()
        .id(field_el_id)
        .h(px(24.))
        .px(px(7.))
        .rounded(px(5.))
        .bg(p.control_bg)
        .border_1()
        .border_color(border_col)
        .overflow_hidden()
        .flex()
        .flex_row()
        .items_center()
        .cursor(gpui::CursorStyle::IBeam)
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(move |this, ev: &gpui::MouseDownEvent, window, cx| {
                window.focus(&this.focus_handle, cx);
                this.mouse_down_field(
                    focus_id.clone(),
                    ev.position.x,
                    ev.click_count,
                    ev.modifiers.shift,
                    cx,
                );
                cx.stop_propagation();
            }),
        )
        .child(SettingsTextFieldElement {
            settings: cx.entity().clone(),
            id,
            display_text,
            placeholder: placeholder.into(),
            cursor: state.cursor,
            selection: state.selection_range(),
            prev_scroll_x: state.scroll_x,
            focused,
            caret_visible: focused && caret_visible,
            fg: p.fg,
            fg_dim: p.fg_dim,
            accent: p.accent,
        });

    if let Some(w) = width {
        box_el = box_el.w(px(w));
    } else {
        box_el = box_el.w_full().min_w_0();
    }

    box_el.into_any_element()
}

/// Custom single-line text field element that renders clipped horizontally
/// scrolled text, optional selection highlight, and a blinking vertical caret,
/// while reporting measured per-character X offsets back to [`SettingsWindow`]
/// for click and drag hit-testing.
struct SettingsTextFieldElement {
    settings: Entity<SettingsWindow>,
    id: FieldId,
    display_text: String,
    placeholder: SharedString,
    cursor: usize,
    selection: Option<(usize, usize)>,
    prev_scroll_x: f32,
    focused: bool,
    caret_visible: bool,
    fg: Hsla,
    fg_dim: Hsla,
    accent: Hsla,
}

struct SettingsTextFieldPrepaint {
    selection: Option<PaintQuad>,
    text: Option<(ShapedLine, Point<Pixels>)>,
    caret: Option<PaintQuad>,
}

impl IntoElement for SettingsTextFieldElement {
    type Element = Self;
    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for SettingsTextFieldElement {
    type RequestLayoutState = ();
    type PrepaintState = SettingsTextFieldPrepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let font = cx.global::<crate::settings::Settings>().font();
        let font_size = px(11.5);
        let inner_width = f32::from(bounds.size.width).max(0.0);

        let (shaped, char_x_offsets, scroll_x, selection, caret) = if self.display_text.is_empty() {
            let placeholder_line = (!self.placeholder.is_empty()).then(|| {
                let run = TextRun {
                    len: self.placeholder.len(),
                    font,
                    color: self.fg_dim,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                    letter_spacing: None,
                };
                window
                    .text_system()
                    .shape_line(self.placeholder.clone(), font_size, &[run])
            });
            let caret = self.caret_visible.then(|| {
                let caret_h = px(13.5).min(bounds.size.height);
                let caret_y = bounds.top() + (bounds.size.height - caret_h) * 0.5;
                PaintQuad::new(Bounds::new(
                    point(bounds.left(), caret_y),
                    size(px(TEXT_FIELD_CARET_W), caret_h),
                ))
                .background(self.accent)
            });
            (
                placeholder_line.map(|l| (l, point(bounds.left(), bounds.top()))),
                vec![0.0],
                0.0,
                None,
                caret,
            )
        } else {
            let run = TextRun {
                len: self.display_text.len(),
                font,
                color: self.fg,
                background_color: None,
                underline: None,
                strikethrough: None,
                letter_spacing: None,
            };
            let line = window.text_system().shape_line(
                SharedString::from(self.display_text.clone()),
                font_size,
                &[run],
            );
            let mut offsets = Vec::with_capacity(self.display_text.chars().count() + 1);
            for (byte_idx, _) in self.display_text.char_indices() {
                offsets.push(f32::from(line.x_for_index(byte_idx)));
            }
            let text_w = f32::from(line.width);
            offsets.push(text_w);

            let max_char = offsets.len().saturating_sub(1);
            let cursor = self.cursor.min(max_char);
            let caret_x = offsets[cursor];
            let scroll_x = if self.focused {
                compute_text_field_scroll_x(
                    self.prev_scroll_x,
                    caret_x,
                    text_w,
                    inner_width,
                    TEXT_FIELD_CARET_W,
                )
            } else {
                0.0
            };

            let selection = if self.focused
                && let Some((s, e)) = self.selection
            {
                let x0 = (offsets[s.min(max_char)] - scroll_x).clamp(0.0, inner_width);
                let x1 = (offsets[e.min(max_char)] - scroll_x).clamp(0.0, inner_width);
                if x1 > x0 {
                    let sel_h = px(15.).min(bounds.size.height);
                    let sel_y = bounds.top() + (bounds.size.height - sel_h) * 0.5;
                    Some(
                        PaintQuad::new(Bounds::new(
                            point(bounds.left() + px(x0), sel_y),
                            size(px(x1 - x0), sel_h),
                        ))
                        .background(self.accent.opacity(0.28)),
                    )
                } else {
                    None
                }
            } else {
                None
            };

            let caret = self.caret_visible.then(|| {
                let caret_h = px(13.5).min(bounds.size.height);
                let caret_y = bounds.top() + (bounds.size.height - caret_h) * 0.5;
                let draw_x =
                    (caret_x - scroll_x).clamp(0.0, (inner_width - TEXT_FIELD_CARET_W).max(0.0));
                PaintQuad::new(Bounds::new(
                    point(bounds.left() + px(draw_x), caret_y),
                    size(px(TEXT_FIELD_CARET_W), caret_h),
                ))
                .background(self.accent)
            });

            (
                Some((line, point(bounds.left() - px(scroll_x), bounds.top()))),
                offsets,
                scroll_x,
                selection,
                caret,
            )
        };

        let id = self.id.clone();
        let origin_x = f32::from(bounds.left());
        self.settings.update(cx, |win, _| {
            if let Some(f) = win.fields.get_mut(&id) {
                f.scroll_x = scroll_x;
            }
            win.field_layouts.insert(
                id,
                TextFieldLayout {
                    origin_x,
                    inner_width,
                    scroll_x,
                    char_x_offsets,
                },
            );
        });

        SettingsTextFieldPrepaint {
            selection,
            text: shaped,
            caret,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_content_mask(
            Some(ContentMask {
                bounds,
                ..Default::default()
            }),
            |window| {
                if let Some(sel) = prepaint.selection.take() {
                    window.paint_quad(sel);
                }
                if let Some((line, origin)) = prepaint.text.take() {
                    line.paint(
                        origin,
                        bounds.size.height,
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    )
                    .ok();
                }
                if let Some(caret) = prepaint.caret.take() {
                    window.paint_quad(caret);
                }
            },
        );
    }
}

#[derive(Clone, Copy)]
pub(super) enum ButtonStyle {
    Primary,
    Secondary,
    Danger,
}

/// Compact button used across Multiplexer controls and footer actions.
pub(super) fn action_button(
    p: &Palette,
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    style: ButtonStyle,
    on_click: impl Fn(&mut SettingsWindow, &mut Context<SettingsWindow>) + 'static,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let (bg, fg, border, hover_bg) = match style {
        ButtonStyle::Primary => (p.accent, p.accent_fg, p.accent, p.accent.opacity(0.88)),
        ButtonStyle::Secondary => (p.control_bg, p.fg, p.border, p.hover_bg),
        ButtonStyle::Danger => (
            p.danger.opacity(0.16),
            p.danger,
            p.danger.opacity(0.45),
            p.danger.opacity(0.26),
        ),
    };

    div()
        .id(id.into())
        .flex_none()
        .whitespace_nowrap()
        .h(px(24.))
        .px(px(9.))
        .rounded(px(5.))
        .bg(bg)
        .border_1()
        .border_color(border)
        .hover(move |s| s.bg(hover_bg))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(11.5))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(fg)
        .cursor(gpui::CursorStyle::PointingHand)
        .on_click(cx.listener(move |this, _, _, cx| {
            this.blur_active_field(cx);
            this.close_dropdown(cx);
            on_click(this, cx);
        }))
        .child(label.into())
        .into_any_element()
}
