//! Reusable Liquid Glass card and floating panel containers.

use gpui::{
    BoxShadow, ColorExt, ColorSpace, Div, Hsla, IntoElement, ParentElement, Pixels, Styled, div,
    linear_color_stop, linear_gradient, px,
};

use super::{
    OVERLAY_BLUR, RimIntensity, card_outer_border, card_rim_gradient, card_shadows, floating_fill,
    floating_shadows, noise_overlay, specular_rim_gradient,
};

/// Wrap `body` in a complete Liquid Glass floating panel:
/// - 1px-padded outer squircle painted with a 135° Oklab Fresnel specular rim
/// - [`OVERLAY_BLUR`] GPU backdrop blur behind the entire rim + fill
/// - multi-layer [`floating_shadows`] (ambient float + contact + inner rim +
///   top catchlight + bottom bounce-light)
/// - translucent [`floating_fill`] Oklab top-sheen surface
/// - 1:1 tiled 64×64 frosted micro-grain texture overlay behind `body`
pub fn floating_glass_panel(
    body: impl IntoElement,
    base_bg: Hsla,
    radius: Pixels,
    dark: bool,
) -> Div {
    let inner = div()
        .relative()
        .flex()
        .flex_col()
        .rounded(radius)
        .rounded_smoothing_ios()
        .overflow_hidden()
        .bg(floating_fill(base_bg, true))
        .child(noise_overlay(dark, radius))
        .child(body);

    div()
        .flex()
        .flex_col()
        .p(px(1.))
        .rounded(radius + px(1.))
        .rounded_smoothing_ios()
        .backdrop_blur(OVERLAY_BLUR)
        .bg(specular_rim_gradient(dark, RimIntensity::Rest))
        .shadow(floating_shadows(dark))
        .child(inner)
}

/// Wrap `body` in the standard double-beveled card used by buffer panes, Helm,
/// and transient popups when `buffer-bevel` is enabled.
///
/// Shares one exact frame everywhere: outer groove (`bevel_outer`, 11px radius),
/// inner 1px specular catchlight ring (135° Oklab Fresnel gradient in Liquid
/// Glass mode, brightening on the focused pane; flat `bevel_inner` otherwise),
/// subtle top-lip highlight, and subtle card shadow.
#[allow(clippy::too_many_arguments)]
pub fn beveled_card(
    body: impl IntoElement,
    card_bg: Hsla,
    bevel_outer: Hsla,
    bevel_inner: Hsla,
    dark: bool,
    selected: bool,
    glass: bool,
) -> Div {
    let shadow_alpha = if dark { 0.35 } else { 0.07 };
    // Subtle white top highlight along the upper lip of the beveled card —
    // slightly brighter on the focused pane.
    let mut top_highlight = if dark {
        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px(18.))
            .max_h_full()
            .rounded_t(px(9.))
            .border_t_1()
            .border_color(gpui::white().opacity(if selected { 0.10 } else { 0.04 }))
            .bg(linear_gradient(
                180.,
                linear_color_stop(
                    gpui::white().opacity(if selected { 0.04 } else { 0.015 }),
                    0.,
                ),
                linear_color_stop(gpui::transparent_black(), 6. / 18.),
            )
            .color_space(ColorSpace::Oklab))
    } else {
        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px(18.))
            .max_h_full()
            .rounded_t(px(9.))
            .border_t_1()
            .border_color(gpui::white().opacity(if selected { 0.96 } else { 0.65 }))
    };
    if glass {
        top_highlight = top_highlight.rounded_smoothing_ios();
    }

    if glass {
        let rim = card_rim_gradient(
            dark,
            if selected {
                RimIntensity::Active
            } else {
                RimIntensity::Rest
            },
        );
        let content = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .relative()
            .rounded(px(9.))
            .rounded_smoothing_ios()
            .bg(card_bg)
            .overflow_hidden()
            .child(top_highlight)
            .child(body);
        let rim_ring = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .p(px(1.))
            .rounded(px(10.))
            .rounded_smoothing_ios()
            .bg(rim)
            .child(content);
        div()
            .flex()
            .flex_col()
            .rounded(px(11.))
            .rounded_smoothing_ios()
            .border_1()
            .border_color(card_outer_border(dark))
            .shadow(card_shadows(dark))
            .child(rim_ring)
    } else {
        let inner = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .relative()
            .rounded(px(10.))
            .border_1()
            .border_color(bevel_inner)
            .bg(card_bg)
            .overflow_hidden()
            .child(top_highlight)
            .child(body);
        div()
            .flex()
            .flex_col()
            .rounded(px(11.))
            .border_1()
            .border_color(bevel_outer)
            .shadow(vec![BoxShadow {
                color: gpui::black().opacity(shadow_alpha).into(),
                blur_radius: px(4.),
                spread_radius: px(0.),
                offset: gpui::point(px(0.), px(1.)),
                inset: false,
            }])
            .child(inner)
    }
}

/// Floating frosted-glass variant of [`beveled_card`] used when Helm or
/// Transient panels float over the live editor buffer in Liquid Glass mode.
/// Preserves the exact 2px-per-side double-bevel geometry while adding
/// [`OVERLAY_BLUR`], translucent [`floating_fill`], diagonal specular rim,
/// micro-grain noise, and floating elevation shadows.
#[allow(clippy::too_many_arguments)]
pub fn floating_beveled_card(
    body: impl IntoElement,
    base_bg: Hsla,
    _bevel_outer: Hsla,
    dark: bool,
    selected: bool,
) -> Div {
    let rim = card_rim_gradient(
        dark,
        if selected {
            RimIntensity::Active
        } else {
            RimIntensity::Rest
        },
    );
    let content = div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .relative()
        .rounded(px(9.))
        .rounded_smoothing_ios()
        .bg(floating_fill(base_bg, true))
        .overflow_hidden()
        .child(noise_overlay(dark, px(9.)))
        .child(body);
    let rim_ring = div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .p(px(1.))
        .rounded(px(10.))
        .rounded_smoothing_ios()
        .bg(rim)
        .child(content);
    div()
        .flex()
        .flex_col()
        .rounded(px(11.))
        .rounded_smoothing_ios()
        .border_1()
        .border_color(card_outer_border(dark))
        .backdrop_blur(OVERLAY_BLUR)
        .shadow(floating_shadows(dark))
        .child(rim_ring)
}
