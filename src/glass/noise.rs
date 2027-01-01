//! Frosted micro-grain texture overlay for Liquid Glass surfaces.

use std::sync::{Arc, OnceLock};

use gpui::{
    App, Bounds, ContentMask, Corners, Div, Element, ElementId, GlobalElementId,
    InspectorElementId, IntoElement, LayoutId, ParentElement, Pixels, RenderImage, Style, Styled,
    Window, div, point, px, relative, size,
};

use super::SQUIRCLE;

/// Tile size (logical px) of the bundled frosted micro-grain texture.
const NOISE_TILE_PX: f32 = 64.0;

/// Seamless 64×64 monochrome high-pass micro-grain PNG layered over blurred
/// glass panels at ~2–2.5% opacity to break up flat gradient/blur banding.
const NOISE_PNG: &[u8] = include_bytes!("../../assets/textures/glass-noise-64.png");

/// Decode and cache the 64×64 tileable monochrome micro-grain [`RenderImage`]
/// with subtle physical frosted-glass alpha (~2.5% dark / ~2.0% light).
pub fn noise_render_image(dark: bool) -> Option<Arc<RenderImage>> {
    static DARK_NOISE: OnceLock<Option<Arc<RenderImage>>> = OnceLock::new();
    static LIGHT_NOISE: OnceLock<Option<Arc<RenderImage>>> = OnceLock::new();

    let cell = if dark { &DARK_NOISE } else { &LIGHT_NOISE };
    cell.get_or_init(|| {
        let mut rgba = image::load_from_memory(NOISE_PNG).ok()?.to_rgba8();
        // ~2.5% alpha on dark surfaces, ~2.0% on light surfaces breaks up flat
        // blur/gradient banding without introducing visible grit.
        let alpha_u8: u8 = if dark { 7 } else { 5 };
        for px_rgba in rgba.pixels_mut() {
            // Monochrome: R == G == B, so BGRA byte order is identical to RGBA.
            px_rgba[3] = alpha_u8;
        }
        Some(Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])))
    })
    .clone()
}

/// Paint the cached 64×64 frosted micro-grain texture tiled 1:1 across
/// `bounds`, clipping outer corners cleanly to `corner_radii`.
pub fn paint_tiled_noise(
    bounds: Bounds<Pixels>,
    corner_radii: Corners<Pixels>,
    dark: bool,
    window: &mut Window,
) {
    let Some(img) = noise_render_image(dark) else {
        return;
    };
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let cols = (w / NOISE_TILE_PX).ceil() as usize;
    let rows = (h / NOISE_TILE_PX).ceil() as usize;
    let tile_sz = size(px(NOISE_TILE_PX), px(NOISE_TILE_PX));

    window.with_content_mask(
        Some(ContentMask {
            bounds,
            ..Default::default()
        }),
        |window| {
            for r in 0..rows {
                let y = bounds.top() + px(r as f32 * NOISE_TILE_PX);
                for c in 0..cols {
                    let x = bounds.left() + px(c as f32 * NOISE_TILE_PX);
                    let tile_bounds = Bounds::new(point(x, y), tile_sz);
                    let radii = Corners {
                        top_left: if r == 0 && c == 0 {
                            corner_radii.top_left
                        } else {
                            px(0.)
                        },
                        top_right: if r == 0 && c + 1 == cols {
                            corner_radii.top_right
                        } else {
                            px(0.)
                        },
                        bottom_right: if r + 1 == rows && c + 1 == cols {
                            corner_radii.bottom_right
                        } else {
                            px(0.)
                        },
                        bottom_left: if r + 1 == rows && c == 0 {
                            corner_radii.bottom_left
                        } else {
                            px(0.)
                        },
                    };
                    let _ = window.paint_image(
                        bounds,
                        tile_bounds,
                        radii,
                        SQUIRCLE,
                        img.clone(),
                        0,
                        false,
                    );
                }
            }
        },
    );
}

/// Custom non-interactive GPUI element that tiles the 64×64 frosted micro-grain
/// texture across its full bounds without stretching.
struct NoiseOverlayElement {
    dark: bool,
    corners: Corners<Pixels>,
}

impl IntoElement for NoiseOverlayElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for NoiseOverlayElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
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
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        _cx: &mut App,
    ) {
        paint_tiled_noise(bounds, self.corners, self.dark, window);
    }
}

/// Absolute full-bleed micro-grain overlay layer for frosted glass panels with
/// uniform corner radius `radius`. Insert before panel content so the grain
/// textures the glass fill while text stays razor-sharp above it.
pub fn noise_overlay(dark: bool, radius: Pixels) -> Div {
    noise_overlay_corners(dark, Corners::all(radius))
}

/// Absolute full-bleed micro-grain overlay layer with per-corner radii (e.g.
/// rounded top corners matching a beveled card and square bottom edge for an
/// overlaid frosted pane header).
pub fn noise_overlay_corners(dark: bool, corners: Corners<Pixels>) -> Div {
    div()
        .absolute()
        .inset_0()
        .child(NoiseOverlayElement { dark, corners })
}
