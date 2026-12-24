//! Theme-derived palette and reusable GPUI controls for the Settings window.

use gpui::{
    AnyElement, ColorExt, Context, Div, Hsla, IntoElement, ParentElement, SharedString, Styled,
    deferred, div, prelude::*, px,
};

use crate::theme::Theme;

use super::{DropdownId, FieldId, SettingsWindow};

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
    pub glass: bool,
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
            gpui::white().opacity(if glass { 0.14 } else { 0.11 })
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
            glass,
        }
    }
}

/// A titled group of setting rows inside a soft rounded card.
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
        .rounded(px(if p.glass { 9. } else { 7. }))
        .border_1()
        .border_color(p.border)
        .flex()
        .flex_col();
    if p.glass {
        body = body
            .rounded_smoothing_ios()
            .bg(crate::glass::card_fill(p.card_bg, true))
            .shadow(crate::glass::card_shadows(p.dark));
    } else {
        body = body.bg(p.card_bg);
    }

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

/// Subtle pill indicating `init.scm` sets this option.
pub(super) fn override_badge(p: &Palette) -> impl IntoElement {
    div()
        .px(px(5.))
        .py(px(0.5))
        .rounded_full()
        .bg(p.warning.opacity(0.18))
        .border_1()
        .border_color(p.warning.opacity(0.45))
        .text_size(px(9.5))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(p.warning)
        .child("init.scm")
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

/// Option for [`dropdown`].
pub(super) struct DropdownItem {
    pub value: String,
    pub label: String,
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

        let mut panel = div()
            .occlude()
            .absolute()
            .right_0()
            .top(px(28.))
            .w(px(width.max(190.)))
            .max_h(px(240.))
            .rounded(px(if p.glass { 10. } else { 7. }))
            .border_1()
            .border_color(crate::glass::floating_border(p.dark, p.border, p.glass))
            .p(px(4.))
            .flex()
            .flex_col()
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|_, _, _, cx| {
                    cx.stop_propagation();
                }),
            );
        if p.glass {
            panel = panel
                .rounded_smoothing_ios()
                .backdrop_blur(crate::glass::OVERLAY_BLUR)
                .bg(crate::glass::floating_fill(p.card_bg, true))
                .shadow(crate::glass::floating_shadows(p.dark));
        } else {
            let shadow = gpui::BoxShadow::new(
                px(0.),
                px(6.),
                gpui::black().opacity(if p.dark { 0.45 } else { 0.16 }),
            )
            .blur_radius(px(16.));
            panel = panel.bg(p.card_bg).shadow(vec![shadow]);
        }

        if searchable {
            let filter_state = this
                .fields
                .get(&FieldId::FontFilter)
                .cloned()
                .unwrap_or_default();
            panel = panel.child(div().mb(px(4.)).child(render_text_box(
                p,
                FieldId::FontFilter,
                &filter_state,
                "Filter fonts…",
                true,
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

        panel = panel.child(list);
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
    render_text_box_inner(p, id, &state, placeholder.into(), focused, false, width, cx)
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
    render_text_box_inner(p, id, &state, placeholder.into(), focused, true, width, cx)
}

fn render_text_box(
    p: &Palette,
    id: FieldId,
    state: &super::TextFieldState,
    placeholder: impl Into<SharedString>,
    focused: bool,
    width: Option<f32>,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    render_text_box_inner(p, id, state, placeholder, focused, false, width, cx)
}

#[allow(clippy::too_many_arguments)]
fn render_text_box_inner(
    p: &Palette,
    id: FieldId,
    state: &super::TextFieldState,
    placeholder: impl Into<SharedString>,
    focused: bool,
    masked: bool,
    width: Option<f32>,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let border_col = if focused { p.accent } else { p.border };
    let chars: Vec<char> = if masked {
        vec!['•'; state.text.chars().count()]
    } else {
        state.text.chars().collect()
    };
    let caret = || div().flex_none().w(px(1.5)).h(px(12.)).bg(p.accent);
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
        .text_size(px(11.5))
        .text_color(p.fg)
        .cursor(gpui::CursorStyle::IBeam)
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(move |this, _, window, cx| {
                window.focus(&this.focus_handle, cx);
                this.focus_field(focus_id.clone(), cx);
                cx.stop_propagation();
            }),
        );

    if let Some(w) = width {
        box_el = box_el.w(px(w));
    } else {
        box_el = box_el.w_full();
    }

    if chars.is_empty() {
        if focused {
            box_el = box_el.child(caret());
        }
        box_el = box_el.child(div().text_color(p.fg_dim).child(placeholder.into()));
    } else if !focused {
        let display: String = chars.iter().collect();
        box_el = box_el.child(SharedString::from(display));
    } else {
        let split = state.cursor.min(chars.len());
        let left: String = chars[..split].iter().collect();
        let right: String = chars[split..].iter().collect();
        if !left.is_empty() {
            box_el = box_el.child(SharedString::from(left));
        }
        box_el = box_el.child(caret());
        if !right.is_empty() {
            box_el = box_el.child(SharedString::from(right));
        }
    }

    box_el.into_any_element()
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
        .h(px(24.))
        .px(px(9.))
        .rounded(px(if p.glass { 6. } else { 5. }))
        .when(p.glass, |d| {
            d.rounded_smoothing_ios()
                .bg(crate::glass::pill_fill(bg, p.dark))
                .shadow(crate::glass::pill_shadows(p.dark))
        })
        .when(!p.glass, |d| d.bg(bg))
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
