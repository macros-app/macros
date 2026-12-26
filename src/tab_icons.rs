//! Adaptive monochrome squircle tab icons for title-bar tabs, the workspace
//! buffer switcher, and per-buffer title headers.
//!
//! Each [`TabIcon`] resolves to a bundled 256×256 monochrome glyph mask PNG
//! under `assets/icons/tabs/` and is composited at runtime onto a dark or light
//! monochrome squircle tile matching the active [`Theme`], automatically
//! switching whenever the dark/light theme changes.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use gpui::{
    AnyElement, App, AssetSource, ImageSource, IntoElement, ObjectFit, RenderImage, Styled,
    StyledImage, Window, px,
};

use crate::terminal_name::{AiAgent, detect_agent_from_buffer_name};
use crate::theme::Theme;

/// Visual polarity for monochrome tab icons, matching the active theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IconAppearance {
    Dark,
    Light,
}

impl IconAppearance {
    /// Resolve the icon appearance from a [`Theme`].
    pub fn from_theme(theme: &Theme) -> Self {
        if crate::glass::is_dark(theme.title_bar_bg()) {
            Self::Dark
        } else {
            Self::Light
        }
    }

    /// Resolve the active icon appearance from the live [`Theme`] global,
    /// falling back to the window's OS appearance before the theme loads.
    pub fn from_context(window: &Window, cx: &App) -> Self {
        cx.try_global::<Theme>().map_or_else(
            || {
                if crate::gui_settings::is_dark_appearance(window.appearance()) {
                    Self::Dark
                } else {
                    Self::Light
                }
            },
            Self::from_theme,
        )
    }
}

/// Visual icon displayed to the left of a tab label and on the left side of
/// each buffer's title header bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TabIcon {
    // Real AI coding agent brand icons.
    Antigravity,
    Claude,
    Cursor,
    Codex,
    Gemini,
    Copilot,
    Aider,
    OpenCode,

    // Common buffer, language, and tool tab types.
    Terminal,
    Macros,
    Rust,
    Python,
    TypeScript,
    JavaScript,
    Scheme,
    C,
    Cpp,
    Go,
    Zig,
    Java,
    Ruby,
    Lua,
    Html,
    Css,
    Json,
    Config,
    Sql,
    Markdown,
    Org,
    Grid,
    Hex,
    Git,
    Folder,
    Search,
    Web,
    Help,
    Debug,
    Image,
    Code,
    Text,
    File,
}

impl TabIcon {
    /// Every bundled tab icon variant (used by tests to verify asset coverage
    /// and SVG rasterization).
    #[cfg(test)]
    pub const ALL: &'static [Self] = &[
        Self::Antigravity,
        Self::Claude,
        Self::Cursor,
        Self::Codex,
        Self::Gemini,
        Self::Copilot,
        Self::Aider,
        Self::OpenCode,
        Self::Terminal,
        Self::Macros,
        Self::Rust,
        Self::Python,
        Self::TypeScript,
        Self::JavaScript,
        Self::Scheme,
        Self::C,
        Self::Cpp,
        Self::Go,
        Self::Zig,
        Self::Java,
        Self::Ruby,
        Self::Lua,
        Self::Html,
        Self::Css,
        Self::Json,
        Self::Config,
        Self::Sql,
        Self::Markdown,
        Self::Org,
        Self::Grid,
        Self::Hex,
        Self::Git,
        Self::Folder,
        Self::Search,
        Self::Web,
        Self::Help,
        Self::Debug,
        Self::Image,
        Self::Code,
        Self::Text,
        Self::File,
    ];

    /// Embedded asset path inside `assets/` for GPUI's `AssetRegistry`.
    pub const fn asset_path(self) -> &'static str {
        match self {
            Self::Antigravity => "icons/tabs/antigravity.png",
            Self::Claude => "icons/tabs/claude.png",
            Self::Cursor => "icons/tabs/cursor.png",
            Self::Codex => "icons/tabs/codex.png",
            Self::Gemini => "icons/tabs/gemini.png",
            Self::Copilot => "icons/tabs/copilot.png",
            Self::Aider => "icons/tabs/aider.png",
            Self::OpenCode => "icons/tabs/opencode.png",
            Self::Terminal => "icons/tabs/terminal.png",
            Self::Macros => "icons/tabs/macros.png",
            Self::Rust => "icons/tabs/rust.png",
            Self::Python => "icons/tabs/python.png",
            Self::TypeScript => "icons/tabs/typescript.png",
            Self::JavaScript => "icons/tabs/javascript.png",
            Self::Scheme => "icons/tabs/scheme.png",
            Self::C => "icons/tabs/c.png",
            Self::Cpp => "icons/tabs/cpp.png",
            Self::Go => "icons/tabs/go.png",
            Self::Zig => "icons/tabs/zig.png",
            Self::Java => "icons/tabs/java.png",
            Self::Ruby => "icons/tabs/ruby.png",
            Self::Lua => "icons/tabs/lua.png",
            Self::Html => "icons/tabs/html.png",
            Self::Css => "icons/tabs/css.png",
            Self::Json => "icons/tabs/json.png",
            Self::Config => "icons/tabs/config.png",
            Self::Sql => "icons/tabs/sql.png",
            Self::Markdown => "icons/tabs/markdown.png",
            Self::Org => "icons/tabs/org.png",
            Self::Grid => "icons/tabs/grid.png",
            Self::Hex => "icons/tabs/hex.png",
            Self::Git => "icons/tabs/git.png",
            Self::Folder => "icons/tabs/folder.png",
            Self::Search => "icons/tabs/search.png",
            Self::Web => "icons/tabs/web.png",
            Self::Help => "icons/tabs/help.png",
            Self::Debug => "icons/tabs/debug.png",
            Self::Image => "icons/tabs/image.png",
            Self::Code => "icons/tabs/code.png",
            Self::Text => "icons/tabs/text.png",
            Self::File => "icons/tabs/file.png",
        }
    }

    /// Map a recognized terminal AI coding agent to its brand squircle icon.
    pub const fn from_agent(agent: AiAgent) -> Self {
        match agent {
            AiAgent::Antigravity => Self::Antigravity,
            AiAgent::Claude => Self::Claude,
            AiAgent::Cursor => Self::Cursor,
            AiAgent::Codex => Self::Codex,
            AiAgent::Gemini => Self::Gemini,
            AiAgent::Copilot => Self::Copilot,
            AiAgent::Aider => Self::Aider,
            AiAgent::OpenCode => Self::OpenCode,
        }
    }
}

type ScaledIconCache = HashMap<(TabIcon, u32, IconAppearance), Arc<RenderImage>>;
type StackedIconCache = HashMap<([Option<TabIcon>; 3], u32, IconAppearance), Arc<RenderImage>>;

const ICON_SRC_DIM: u32 = 256;

/// Precomputed 256×256 monochrome squircle surface (neutral luma + anti-aliased
/// superellipse alpha) for either dark or light mode.
struct SquircleBase {
    bg_luma: Vec<u8>,
    alpha: Vec<u8>,
    ink_luma: f32,
}

/// Analytic superellipse signed distance in pixels from the 256×256 squircle
/// boundary (positive inside, negative outside).
fn squircle_sdf(x: f32, y: f32) -> f32 {
    const RADIUS: f32 = 123.4;
    const EXPONENT: f32 = 3.5;
    let ux = (x - 127.5).abs() / RADIUS;
    let uy = (y - 127.5).abs() / RADIUS;
    if ux == 0.0 && uy == 0.0 {
        return RADIUS;
    }
    let f = (ux.powf(EXPONENT) + uy.powf(EXPONENT)).powf(1.0 / EXPONENT);
    let gx = ux.powf(EXPONENT - 1.0) * f.powf(1.0 - EXPONENT);
    let gy = uy.powf(EXPONENT - 1.0) * f.powf(1.0 - EXPONENT);
    let gmag = gx.hypot(gy).max(1e-6);
    (1.0 - f) * RADIUS / gmag
}

fn build_squircle_base(appearance: IconAppearance) -> SquircleBase {
    let dark = appearance == IconAppearance::Dark;
    let len = (ICON_SRC_DIM * ICON_SRC_DIM) as usize;
    let mut bg_luma = vec![0u8; len];
    let mut alpha = vec![0u8; len];

    for y in 0..ICON_SRC_DIM {
        let t = y as f32 / (ICON_SRC_DIM - 1) as f32;
        let bg = if dark {
            50.0 + (29.0 - 50.0) * t
        } else {
            252.0 + (230.0 - 252.0) * t
        };
        for x in 0..ICON_SRC_DIM {
            let sd = squircle_sdf(x as f32, y as f32);
            let cov = (sd + 0.5).clamp(0.0, 1.0);
            if cov <= 0.0 {
                continue;
            }
            let mut luma = bg;
            if sd < 4.5 {
                if dark {
                    let rim_t = (1.0 - sd.max(0.0) / 4.2).max(0.0);
                    luma = (bg + (40.0 - 16.0 * t) * rim_t).min(255.0);
                } else {
                    let rim_t = (1.0 - sd.max(0.0) / 4.0).max(0.0);
                    luma = (bg - (34.0 + 10.0 * t) * rim_t).max(0.0);
                }
            }
            let idx = (y * ICON_SRC_DIM + x) as usize;
            bg_luma[idx] = luma.round().clamp(0.0, 255.0) as u8;
            alpha[idx] = (cov * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }

    SquircleBase {
        bg_luma,
        alpha,
        ink_luma: if dark { 242.0 } else { 26.0 },
    }
}

fn squircle_base(appearance: IconAppearance) -> &'static SquircleBase {
    static DARK: OnceLock<SquircleBase> = OnceLock::new();
    static LIGHT: OnceLock<SquircleBase> = OnceLock::new();
    match appearance {
        IconAppearance::Dark => DARK.get_or_init(|| build_squircle_base(IconAppearance::Dark)),
        IconAppearance::Light => LIGHT.get_or_init(|| build_squircle_base(IconAppearance::Light)),
    }
}

/// Load a bundled 256×256 monochrome glyph PNG, composite it onto the dark or
/// light monochrome squircle tile, and return premultiplied RGBA8 scaled to
/// `px_size`.
fn load_premultiplied_rgba(
    icon: TabIcon,
    px_size: u32,
    appearance: IconAppearance,
) -> Option<image::RgbaImage> {
    let bytes = crate::assets::Assets
        .load(icon.asset_path())
        .ok()
        .flatten()?;
    let mask = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
        .ok()?
        .into_rgba8();
    if mask.width() != ICON_SRC_DIM || mask.height() != ICON_SRC_DIM {
        return None;
    }

    let base = squircle_base(appearance);
    let mut rgba = image::RgbaImage::new(ICON_SRC_DIM, ICON_SRC_DIM);
    for (idx, (out_px, mask_px)) in rgba.pixels_mut().zip(mask.pixels()).enumerate() {
        let sa = base.alpha[idx];
        if sa == 0 {
            *out_px = image::Rgba([0, 0, 0, 0]);
            continue;
        }
        let g = mask_px[3] as f32 / 255.0;
        let c = base.bg_luma[idx] as f32 * (1.0 - g) + base.ink_luma * g;
        let straight = c.round().clamp(0.0, 255.0) as u32;
        let premul = ((straight * sa as u32 + 127) / 255) as u8;
        *out_px = image::Rgba([premul, premul, premul, sa]);
    }

    if rgba.width() != px_size || rgba.height() != px_size {
        rgba = image::imageops::resize(
            &rgba,
            px_size,
            px_size,
            image::imageops::FilterType::CatmullRom,
        );
    }
    Some(rgba)
}

/// Convert premultiplied RGBA8 into straight BGRA8 in place for GPUI's `RenderImage`.
fn premul_rgba_to_straight_bgra(rgba: &mut image::RgbaImage) {
    for p in rgba.pixels_mut() {
        let a = p[3] as u32;
        let unpremul = |c: u8| {
            (c as u32 * 255 + a / 2)
                .checked_div(a)
                .map_or(0, |v| v.min(255) as u8)
        };
        let (r, g, b) = (unpremul(p[0]), unpremul(p[1]), unpremul(p[2]));
        p[0] = b;
        p[1] = g;
        p[2] = r;
    }
}

/// Bilinear sample of premultiplied RGBA8 at floating-point `(x, y)`.
fn sample_premul_bilinear(img: &image::RgbaImage, x: f32, y: f32) -> [f32; 4] {
    let w = img.width() as i32;
    let h = img.height() as i32;
    let x0 = x.floor() as i32;
    let y0 = y.floor() as i32;
    let fx = x - x0 as f32;
    let fy = y - y0 as f32;
    let fetch = |ix: i32, iy: i32| -> [f32; 4] {
        if ix < 0 || iy < 0 || ix >= w || iy >= h {
            [0.0; 4]
        } else {
            let p = img.get_pixel(ix as u32, iy as u32);
            [p[0] as f32, p[1] as f32, p[2] as f32, p[3] as f32]
        }
    };
    let p00 = fetch(x0, y0);
    let p10 = fetch(x0 + 1, y0);
    let p01 = fetch(x0, y0 + 1);
    let p11 = fetch(x0 + 1, y0 + 1);
    let w00 = (1.0 - fx) * (1.0 - fy);
    let w10 = fx * (1.0 - fy);
    let w01 = (1.0 - fx) * fy;
    let w11 = fx * fy;
    [
        p00[0] * w00 + p10[0] * w10 + p01[0] * w01 + p11[0] * w11,
        p00[1] * w00 + p10[1] * w10 + p01[1] * w01 + p11[1] * w11,
        p00[2] * w00 + p10[2] * w10 + p01[2] * w01 + p11[2] * w11,
        p00[3] * w00 + p10[3] * w10 + p01[3] * w01 + p11[3] * w11,
    ]
}

struct LayerPlacement {
    cx: f32,
    cy: f32,
    target_size: f32,
    angle_deg: f32,
    shadow_strength: f32,
}

/// Composite `src` rotated by `placement.angle_deg` (counter-clockwise when
/// negative) centered at `(placement.cx, placement.cy)` onto premultiplied
/// `dst`, with an optional soft drop shadow behind it to separate stacked icons.
fn composite_rotated_layer(
    dst: &mut [[f32; 4]],
    dst_size: (u32, u32),
    src: &image::RgbaImage,
    placement: LayerPlacement,
) {
    let (dst_w, dst_h) = dst_size;
    let LayerPlacement {
        cx,
        cy,
        target_size,
        angle_deg,
        shadow_strength,
    } = placement;
    let rad = angle_deg.to_radians();
    let cos_a = rad.cos();
    let sin_a = rad.sin();
    let src_size = src.width() as f32;
    let inv_scale = src_size / target_size.max(1.0);
    let half_src = (src_size - 1.0) * 0.5;

    // 2×2 supersampling inside each output pixel eliminates diagonal edge jaggies.
    let sample_at = |px: f32, py: f32| -> [f32; 4] {
        let mut acc = [0.0f32; 4];
        for oy in [-0.25f32, 0.25] {
            for ox in [-0.25f32, 0.25] {
                let dx = (px + ox) - cx;
                let dy = (py + oy) - cy;
                let rx = (dx * cos_a + dy * sin_a) * inv_scale + half_src;
                let ry = (-dx * sin_a + dy * cos_a) * inv_scale + half_src;
                let s = sample_premul_bilinear(src, rx, ry);
                acc[0] += s[0];
                acc[1] += s[1];
                acc[2] += s[2];
                acc[3] += s[3];
            }
        }
        [acc[0] * 0.25, acc[1] * 0.25, acc[2] * 0.25, acc[3] * 0.25]
    };

    let mut layer = vec![[0.0f32; 4]; (dst_w * dst_h) as usize];
    for y in 0..dst_h {
        for x in 0..dst_w {
            layer[(y * dst_w + x) as usize] = sample_at(x as f32 + 0.5, y as f32 + 0.5);
        }
    }

    if shadow_strength > 0.0 {
        let sx_off = (target_size * 0.065).round() as i32;
        let sy_off = (target_size * 0.03).round() as i32;
        for y in 0..dst_h as i32 {
            for x in 0..dst_w as i32 {
                // Soft 3×3 blur of the shifted layer alpha for a subtle card separation shadow.
                let mut alpha_sum = 0.0f32;
                for ky in -1..=1 {
                    for kx in -1..=1 {
                        let sx = x - sx_off + kx;
                        let sy = y - sy_off + ky;
                        if sx >= 0 && sy >= 0 && sx < dst_w as i32 && sy < dst_h as i32 {
                            alpha_sum += layer[(sy as u32 * dst_w + sx as u32) as usize][3];
                        }
                    }
                }
                let sa = (alpha_sum / 9.0) * shadow_strength / 255.0;
                if sa > 0.001 {
                    let idx = (y as u32 * dst_w + x as u32) as usize;
                    let d = dst[idx];
                    let inv = 1.0 - sa;
                    dst[idx] = [
                        d[0] * inv,
                        d[1] * inv,
                        d[2] * inv,
                        (sa * 255.0 + d[3] * inv).min(255.0),
                    ];
                }
            }
        }
    }

    // Porter-Duff SrcOver in premultiplied RGBA.
    for (d, s) in dst.iter_mut().zip(layer.iter()) {
        let sa = s[3] / 255.0;
        if sa > 0.001 {
            let inv = 1.0 - sa;
            d[0] = (s[0] + d[0] * inv).min(255.0);
            d[1] = (s[1] + d[1] * inv).min(255.0);
            d[2] = (s[2] + d[2] * inv).min(255.0);
            d[3] = (s[3] + d[3] * inv).min(255.0);
        }
    }
}

/// Composite up to 3 stacked workspace tab icons into one exact 1:1 device-pixel
/// `RenderImage`: the top icon (first buffer opened) is tilted `-9°`, the second
/// icon behind it is slightly less tilted (`-3°`), and any 3rd+ icon sits flat
/// (`0°`) stacked behind.
fn load_stacked_tab_icons(
    icons: &[TabIcon],
    device_px: u32,
    appearance: IconAppearance,
) -> Option<Arc<RenderImage>> {
    let device_px = device_px.clamp(8, 256);
    let key_icons: [Option<TabIcon>; 3] = [
        icons.first().copied(),
        icons.get(1).copied(),
        icons.get(2).copied(),
    ];
    static STACK_CACHE: OnceLock<Mutex<StackedIconCache>> = OnceLock::new();
    let cache = STACK_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(hit) = guard.get(&(key_icons, device_px, appearance))
    {
        return Some(hit.clone());
    }

    let count = icons.len().min(3);
    if count == 0 {
        return None;
    }
    if count == 1 {
        return load_scaled_tab_icon(icons[0], device_px, appearance);
    }

    let icon_f = device_px as f32;
    let step_x = icon_f * 0.25;
    let canvas_h = (icon_f * 1.18).ceil() as u32;
    let canvas_w = (icon_f * 1.18 + step_x * (count - 1) as f32).ceil() as u32;
    let base_cx = icon_f * 0.59;
    let base_cy = canvas_h as f32 * 0.5;
    // Supersample source PNGs at 2× device_px (clamped to 256) for crisp rotation.
    let src_px = (device_px * 2).min(256);
    let base_shadow = match appearance {
        IconAppearance::Dark => 0.40,
        IconAppearance::Light => 0.22,
    };

    let mut dst = vec![[0.0f32; 4]; (canvas_w * canvas_h) as usize];

    // Paint back-to-front so `icons[0]` (first buffer opened) sits on top.
    for layer_idx in (0..count).rev() {
        let src = load_premultiplied_rgba(icons[layer_idx], src_px, appearance)?;
        let (angle, scale, y_shift) = match (count, layer_idx) {
            (2, 0) => (-9.0f32, 0.96f32, 0.0f32),
            (2, _) => (-3.0f32, 0.92f32, icon_f * 0.02),
            (_, 0) => (-9.0f32, 0.95f32, 0.0f32),
            (_, 1) => (-3.5f32, 0.91f32, icon_f * 0.015),
            _ => (0.0f32, 0.87f32, icon_f * 0.03),
        };
        let cx = base_cx + step_x * layer_idx as f32;
        let cy = base_cy + y_shift;
        let shadow_strength = if layer_idx + 1 < count {
            base_shadow
        } else {
            0.0
        };
        composite_rotated_layer(
            &mut dst,
            (canvas_w, canvas_h),
            &src,
            LayerPlacement {
                cx,
                cy,
                target_size: icon_f * scale,
                angle_deg: angle,
                shadow_strength,
            },
        );
    }

    let mut out = image::RgbaImage::new(canvas_w, canvas_h);
    for (p, src_px) in out.pixels_mut().zip(dst.iter()) {
        p[0] = src_px[0].round().clamp(0.0, 255.0) as u8;
        p[1] = src_px[1].round().clamp(0.0, 255.0) as u8;
        p[2] = src_px[2].round().clamp(0.0, 255.0) as u8;
        p[3] = src_px[3].round().clamp(0.0, 255.0) as u8;
    }
    premul_rgba_to_straight_bgra(&mut out);

    let render_img = Arc::new(RenderImage::new(vec![image::Frame::new(out)]));
    if let Ok(mut guard) = cache.lock() {
        guard.insert((key_icons, device_px, appearance), render_img.clone());
    }
    Some(render_img)
}

/// Decode a bundled 256×256 monochrome glyph PNG, composite it onto the dark or
/// light squircle tile, and high-quality downsample in premultiplied alpha to
/// exact `device_px × device_px` device pixels, cached per
/// `(TabIcon, device_px, IconAppearance)`.
///
/// GPUI's GPU image atlas samples textures with single-level bilinear filtering
/// (no mipmaps), so painting a 256×256 PNG directly into a 44×44 Retina rect
/// produces severe minification aliasing. Prescaling once per DPI and theme
/// polarity to exact 1:1 device pixels gives razor-sharp, smooth edges with
/// zero GPU aliasing and instant dark/light switching.
fn load_scaled_tab_icon(
    icon: TabIcon,
    device_px: u32,
    appearance: IconAppearance,
) -> Option<Arc<RenderImage>> {
    let device_px = device_px.clamp(8, 256);
    static CACHE: OnceLock<Mutex<ScaledIconCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(hit) = guard.get(&(icon, device_px, appearance))
    {
        return Some(hit.clone());
    }

    let mut rgba = load_premultiplied_rgba(icon, device_px, appearance)?;
    premul_rgba_to_straight_bgra(&mut rgba);

    let render_img = Arc::new(RenderImage::new(vec![image::Frame::new(rgba)]));
    if let Ok(mut guard) = cache.lock() {
        guard.insert((icon, device_px, appearance), render_img.clone());
    }
    Some(render_img)
}

/// Render a monochrome squircle tab icon as a fixed-size GPUI image element,
/// rasterized at exact 1:1 device pixels for the window's live scale factor and
/// automatically matching the active dark or light theme.
pub fn render_tab_icon(icon: TabIcon, size_px: f32, dimmed: bool) -> AnyElement {
    let source = ImageSource::Custom(Arc::new(move |window, cx| {
        let device_px = (size_px * window.scale_factor()).round().max(8.0) as u32;
        let appearance = IconAppearance::from_context(window, cx);
        load_scaled_tab_icon(icon, device_px, appearance).map(Ok)
    }));
    let mut el = gpui::img(source)
        .size(px(size_px))
        .flex_none()
        .object_fit(ObjectFit::Contain);
    if dimmed {
        el = el.opacity(0.55);
    }
    el.into_any_element()
}

/// Render a single monochrome squircle icon (when `icons.len() <= 1`) or a
/// collapsed tilted stack (when a workspace tab has 2+ panels: top icon tilted
/// most, second icon slightly less tilted, and 3rd+ stacked flat behind),
/// automatically matching the active dark or light theme.
pub fn render_stacked_tab_icons(icons: &[TabIcon], size_px: f32, dimmed: bool) -> AnyElement {
    if icons.len() <= 1 {
        return render_tab_icon(
            icons.first().copied().unwrap_or(TabIcon::File),
            size_px,
            dimmed,
        );
    }
    let stack: Vec<TabIcon> = icons.iter().copied().take(3).collect();
    let count = stack.len();
    let logical_h = (size_px * 1.18).ceil();
    let logical_w = (size_px * 1.18 + size_px * 0.25 * (count - 1) as f32).ceil();
    let source = ImageSource::Custom(Arc::new(move |window, cx| {
        let device_px = (size_px * window.scale_factor()).round().max(8.0) as u32;
        let appearance = IconAppearance::from_context(window, cx);
        load_stacked_tab_icons(&stack, device_px, appearance).map(Ok)
    }));
    let mut el = gpui::img(source)
        .w(px(logical_w))
        .h(px(logical_h))
        .flex_none()
        .object_fit(ObjectFit::Contain);
    if dimmed {
        el = el.opacity(0.55);
    }
    el.into_any_element()
}

/// Buffer metadata used to choose a [`TabIcon`]. Works uniformly for local
/// documents, remote proxy documents, and remote multiplexer buffer summaries.
#[derive(Debug, Default)]
pub struct TabIconInput<'a> {
    pub name: &'a str,
    pub path: Option<&'a str>,
    pub major_mode: &'a str,
    pub special_mode: Option<&'a str>,
    pub is_terminal: bool,
    pub is_grid: bool,
    pub is_hex: bool,
    pub active_agent: Option<AiAgent>,
}

/// Strip a leading multiplexer `host:` prefix and any trailing `<N>` buffer
/// uniquifier so icon detection sees the underlying buffer/file name.
fn normalize_buffer_name(raw: &str) -> &str {
    let trimmed = raw.trim();
    let bare = trimmed
        .split_once(':')
        .filter(|(host, rest)| {
            !host.is_empty()
                && !rest.is_empty()
                && !host.contains('/')
                && !host.contains('\\')
                && !host.starts_with('*')
                && !host.contains(char::is_whitespace)
        })
        .map_or(trimmed, |(_, rest)| rest);
    bare.rsplit_once('<')
        .filter(|(_, suffix)| {
            suffix.ends_with('>')
                && suffix.len() > 1
                && suffix[..suffix.len() - 1]
                    .chars()
                    .all(|c| c.is_ascii_digit())
        })
        .map_or(bare, |(prefix, _)| prefix)
}

fn icon_from_special_or_mode(mode: &str) -> Option<TabIcon> {
    let lower = mode.trim().to_ascii_lowercase();
    let base = lower.strip_suffix("-mode").unwrap_or(&lower);
    if base.is_empty() || base == "fundamental" {
        return None;
    }

    if base == "term" || base == "shell" || base == "eshell" || base == "comint" {
        return Some(TabIcon::Terminal);
    }
    if base == "grid" {
        return Some(TabIcon::Grid);
    }
    if base == "hex" || base == "hexl" {
        return Some(TabIcon::Hex);
    }
    if base.starts_with("magit") || base.starts_with("git") || base == "diff" || base == "ediff" {
        return Some(TabIcon::Git);
    }
    if base.starts_with("dired") || base == "wdired" {
        return Some(TabIcon::Folder);
    }
    if base == "org" || base.starts_with("org-") {
        return Some(TabIcon::Org);
    }
    if base == "grep" || base == "occur" || base == "diagnostics" || base.starts_with("results") {
        return Some(TabIcon::Search);
    }
    if base.starts_with("skim") || base == "feeds" || base == "eww" {
        return Some(TabIcon::Web);
    }
    if base == "help" || base == "apropos" || base == "latex" || base == "typst" {
        return Some(TabIcon::Help);
    }
    if base == "compile" || base == "compilation" || base.starts_with("dap") {
        return Some(TabIcon::Debug);
    }
    if base == "plot" || base == "mermaid" {
        return Some(TabIcon::Image);
    }
    if base == "welcome"
        || base == "multiplexer"
        || base == "vundo"
        || base == "ibuffer"
        || base == "anvil"
    {
        return Some(TabIcon::Macros);
    }

    match base {
        "rust" => Some(TabIcon::Rust),
        "python" => Some(TabIcon::Python),
        "typescript" | "tsx" => Some(TabIcon::TypeScript),
        "javascript" | "jsx" => Some(TabIcon::JavaScript),
        "scheme" | "steel" | "macros-steel" | "racket" | "clojure" | "lisp" | "emacs-lisp" => {
            Some(TabIcon::Scheme)
        }
        "c" => Some(TabIcon::C),
        "cpp" | "c++" => Some(TabIcon::Cpp),
        "go" | "golang" => Some(TabIcon::Go),
        "zig" => Some(TabIcon::Zig),
        "java" | "scala" | "kotlin" => Some(TabIcon::Java),
        "ruby" => Some(TabIcon::Ruby),
        "lua" => Some(TabIcon::Lua),
        "html" | "xml" => Some(TabIcon::Html),
        "css" | "scss" | "sass" => Some(TabIcon::Css),
        "json" | "jsonc" => Some(TabIcon::Json),
        "toml" | "yaml" | "yml" | "ini" | "conf" | "dockerfile" | "makefile" => {
            Some(TabIcon::Config)
        }
        "sql" => Some(TabIcon::Sql),
        "markdown" | "gfm" | "md" => Some(TabIcon::Markdown),
        "bash" | "sh" | "zsh" | "fish" | "powershell" => Some(TabIcon::Terminal),
        "text" => Some(TabIcon::Text),
        "ocaml" | "haskell" | "elixir" | "r" | "swift" | "csharp" | "php" | "dart" | "nix"
        | "perl" | "erlang" | "julia" | "nim" => Some(TabIcon::Code),
        _ => None,
    }
}

fn icon_from_special_buffer_name(bare_name: &str) -> Option<TabIcon> {
    let lower = bare_name.to_ascii_lowercase();
    if !(lower.starts_with('*') && lower.ends_with('*') && lower.len() > 2) {
        return None;
    }
    let inner = &lower[1..lower.len() - 1];
    if inner.starts_with("magit") || inner.starts_with("ediff") || inner.starts_with("diff") {
        return Some(TabIcon::Git);
    }
    if inner.starts_with("dired") {
        return Some(TabIcon::Folder);
    }
    if inner.starts_with("org") {
        return Some(TabIcon::Org);
    }
    if inner.starts_with("grep")
        || inner.starts_with("occur")
        || inner.starts_with("diagnostics")
        || inner.starts_with("xref")
    {
        return Some(TabIcon::Search);
    }
    if inner.starts_with("skim") || inner.starts_with("feeds") {
        return Some(TabIcon::Web);
    }
    if inner == "help"
        || inner == "apropos"
        || inner == "bindings"
        || inner == "licenses"
        || inner.starts_with("register")
    {
        return Some(TabIcon::Help);
    }
    if inner.starts_with("compilation") || inner.starts_with("dap") || inner.starts_with("test") {
        return Some(TabIcon::Debug);
    }
    if inner.starts_with("plot") {
        return Some(TabIcon::Image);
    }
    if inner.starts_with("terminal") || inner == "shell" || inner == "eshell" {
        return Some(TabIcon::Terminal);
    }
    if matches!(
        inner,
        "scratch" | "messages" | "welcome" | "anvil" | "ibuffer" | "multiplexer" | "vundo"
    ) {
        return Some(TabIcon::Macros);
    }
    None
}

fn icon_from_filename_or_ext(path_or_name: &str) -> Option<TabIcon> {
    let file_name = Path::new(path_or_name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path_or_name);
    let lower_name = file_name.to_ascii_lowercase();

    // Well-known extensionless filenames & dotfiles.
    match lower_name.as_str() {
        "makefile" | "gnumakefile" | "dockerfile" | "containerfile" | "justfile"
        | "cmakelists.txt" | "cargo.lock" | "flake.lock" | "package-lock.json"
        | "pnpm-lock.yaml" | "yarn.lock" | ".gitignore" | ".gitattributes" | ".gitmodules"
        | ".editorconfig" | ".env" | ".env.local" | "rust-toolchain" => {
            return Some(TabIcon::Config);
        }
        "dune" | "dune-project" | "dune-workspace" => return Some(TabIcon::Scheme),
        _ => {}
    }

    let ext = Path::new(&lower_name)
        .extension()
        .and_then(|e| e.to_str())?;
    match ext {
        "rs" => Some(TabIcon::Rust),
        "py" | "pyi" | "pyw" => Some(TabIcon::Python),
        "ts" | "tsx" | "mts" | "cts" => Some(TabIcon::TypeScript),
        "js" | "jsx" | "mjs" | "cjs" => Some(TabIcon::JavaScript),
        "scm" | "ss" | "sld" | "sls" | "steel" | "rkt" | "clj" | "cljs" | "cljc" | "edn" | "el"
        | "lisp" | "lsp" => Some(TabIcon::Scheme),
        "c" | "h" => Some(TabIcon::C),
        "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => Some(TabIcon::Cpp),
        "go" => Some(TabIcon::Go),
        "zig" => Some(TabIcon::Zig),
        "java" | "scala" | "sc" | "sbt" | "kt" | "kts" => Some(TabIcon::Java),
        "rb" | "rake" | "gemspec" => Some(TabIcon::Ruby),
        "lua" => Some(TabIcon::Lua),
        "html" | "htm" | "xhtml" | "xml" | "plist" | "wxs" | "wxi" => Some(TabIcon::Html),
        "css" | "scss" | "sass" | "less" => Some(TabIcon::Css),
        "json" | "jsonc" | "json5" => Some(TabIcon::Json),
        "toml" | "yaml" | "yml" | "ini" | "cfg" | "conf" | "env" | "lock" | "properties"
        | "desktop" => Some(TabIcon::Config),
        "sql" | "sqlite" | "db" => Some(TabIcon::Sql),
        "md" | "markdown" | "mdown" | "mkd" | "mkdn" | "mdx" => Some(TabIcon::Markdown),
        "org" => Some(TabIcon::Org),
        "csv" | "tsv" | "tab" | "psv" | "xlsx" | "xls" => Some(TabIcon::Grid),
        "sh" | "bash" | "zsh" | "fish" | "ps1" | "psm1" | "psd1" | "bat" | "cmd" => {
            Some(TabIcon::Terminal)
        }
        "diff" | "patch" => Some(TabIcon::Git),
        "tex" | "sty" | "cls" | "typ" | "rst" | "adoc" => Some(TabIcon::Help),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "ico" | "icns" | "bmp" | "mmd"
        | "mermaid" => Some(TabIcon::Image),
        "txt" | "text" | "log" => Some(TabIcon::Text),
        "bin" | "wasm" | "o" | "so" | "dylib" | "dll" | "exe" | "a" | "class" => Some(TabIcon::Hex),
        "ml" | "mli" | "hs" | "ex" | "exs" | "r" | "swift" | "cs" | "php" | "dart" | "nix"
        | "v" | "sv" | "nim" | "erl" | "hrl" | "jl" | "pl" | "pm" => Some(TabIcon::Code),
        _ => None,
    }
}

/// Resolve the [`TabIcon`] for a buffer from its live metadata.
pub fn resolve_tab_icon(input: TabIconInput<'_>) -> TabIcon {
    // 1. Terminal buffers: prefer the active AI coding agent's real brand icon,
    //    then fall back to the generic terminal squircle.
    if input.is_terminal {
        if let Some(agent) = input
            .active_agent
            .or_else(|| detect_agent_from_buffer_name(input.name))
        {
            return TabIcon::from_agent(agent);
        }
        return TabIcon::Terminal;
    }

    // 2. First-class non-text buffer kinds.
    if input.is_grid {
        return TabIcon::Grid;
    }
    if input.is_hex {
        return TabIcon::Hex;
    }

    // 3. Explicit special mode (e.g. magit, dired, help, grep, skim, plot).
    if let Some(special) = input.special_mode
        && let Some(icon) = icon_from_special_or_mode(special)
    {
        return icon;
    }

    let bare_name = normalize_buffer_name(input.name);

    // 4. Special `*...*` buffer names (e.g. *scratch*, *Messages*, *magit*).
    if let Some(icon) = icon_from_special_buffer_name(bare_name) {
        return icon;
    }

    // 5. File path / buffer filename extension.
    if let Some(path) = input.path
        && let Some(icon) = icon_from_filename_or_ext(path)
    {
        return icon;
    }
    if let Some(icon) = icon_from_filename_or_ext(bare_name) {
        return icon;
    }

    // 6. Major mode fallback (e.g. `M-x rust-mode` on an untitled buffer).
    if let Some(icon) = icon_from_special_or_mode(input.major_mode) {
        return icon;
    }

    TabIcon::File
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn every_tab_icon_asset_exists_and_decodes_at_high_resolution() {
        let registry = Arc::new(gpui::AssetRegistry::from(crate::assets::Assets));
        let renderer = gpui::SvgRenderer::new(registry.clone());
        for &icon in TabIcon::ALL {
            let path = icon.asset_path();
            let bytes = registry
                .load(path)
                .unwrap_or_else(|| panic!("missing bundled tab icon asset: {path}"));
            let gpui_img = gpui::Image::from_bytes(gpui::ImageFormat::Png, bytes.into_owned());
            let decoded = gpui_img
                .to_image_data(renderer.clone())
                .unwrap_or_else(|e| panic!("failed to decode PNG {path}: {e}"));
            let size = decoded.size(0);
            assert_eq!(
                (size.width.0, size.height.0),
                (256, 256),
                "unexpected resolution for {path}: {size:?}"
            );
            // Verify 1:1 Retina prescaling succeeds in both dark and light modes,
            // stays strictly monochrome (R == G == B), and adapts contrast polarity.
            for appearance in [IconAppearance::Dark, IconAppearance::Light] {
                let scaled = load_scaled_tab_icon(icon, 44, appearance)
                    .unwrap_or_else(|| panic!("failed to prescale {path} for {appearance:?}"));
                assert_eq!((scaled.size(0).width.0, scaled.size(0).height.0), (44, 44));
                let rgba = load_premultiplied_rgba(icon, 44, appearance).unwrap();
                for p in rgba.pixels() {
                    assert_eq!(
                        (p[0], p[1]),
                        (p[1], p[2]),
                        "non-monochrome pixel {p:?} in {path} ({appearance:?})"
                    );
                }
            }

            // Dark mode uses a dark squircle surface; light mode uses a light one.
            let dark_px = load_premultiplied_rgba(icon, 44, IconAppearance::Dark).unwrap();
            let light_px = load_premultiplied_rgba(icon, 44, IconAppearance::Light).unwrap();
            // Sample a clean background pixel inside the top squircle margin.
            let dark_bg = dark_px.get_pixel(22, 4)[0];
            let light_bg = light_px.get_pixel(22, 4)[0];
            assert!(
                dark_bg < 90 && light_bg > 180,
                "expected dark squircle < 90 and light squircle > 180 for {path}, got dark={dark_bg} light={light_bg}"
            );
        }

        // Verify stacked tilted icon compositing for 2-panel and 3-panel workspaces
        // in both dark and light modes.
        for appearance in [IconAppearance::Dark, IconAppearance::Light] {
            let two =
                load_stacked_tab_icons(&[TabIcon::Terminal, TabIcon::Antigravity], 44, appearance)
                    .unwrap();
            assert!(two.size(0).width.0 > 44 && two.size(0).height.0 > 44);
            let three = load_stacked_tab_icons(
                &[TabIcon::Terminal, TabIcon::Antigravity, TabIcon::Rust],
                44,
                appearance,
            )
            .unwrap();
            assert!(three.size(0).width.0 > two.size(0).width.0);
        }
    }

    #[test]
    fn icon_appearance_tracks_theme_dark_and_light_changes() {
        let mut theme = Theme::default();
        theme.set("title-bar-bg", crate::theme::rgb(0x242426));
        assert_eq!(IconAppearance::from_theme(&theme), IconAppearance::Dark);

        theme.set("title-bar-bg", crate::theme::rgb(0xececee));
        assert_eq!(IconAppearance::from_theme(&theme), IconAppearance::Light);

        // Falls back to `background` when `title-bar-bg` is absent.
        let mut bg_only = Theme::default();
        bg_only.set("background", crate::theme::rgb(0xfcfcfc));
        assert_eq!(IconAppearance::from_theme(&bg_only), IconAppearance::Light);
        bg_only.set("background", crate::theme::rgb(0x18181a));
        assert_eq!(IconAppearance::from_theme(&bg_only), IconAppearance::Dark);
    }

    #[test]
    fn resolves_ai_agents_for_local_and_remote_terminals() {
        for (agent, expected, name) in [
            (
                AiAgent::Antigravity,
                TabIcon::Antigravity,
                "Antigravity · add icons",
            ),
            (AiAgent::Claude, TabIcon::Claude, "Claude · fix tests"),
            (AiAgent::Cursor, TabIcon::Cursor, "Cursor · refactor"),
            (AiAgent::Codex, TabIcon::Codex, "Codex · audit"),
            (AiAgent::Gemini, TabIcon::Gemini, "Gemini · explain"),
            (AiAgent::Copilot, TabIcon::Copilot, "Copilot · review"),
            (AiAgent::Aider, TabIcon::Aider, "Aider · patch"),
            (AiAgent::OpenCode, TabIcon::OpenCode, "OpenCode · build"),
        ] {
            // Direct live process detection (even if buffer was renamed).
            assert_eq!(
                resolve_tab_icon(TabIconInput {
                    name: "my-custom-term",
                    is_terminal: true,
                    active_agent: Some(agent),
                    ..Default::default()
                }),
                expected
            );
            // Remote / buffer-name detection (including multiplexer host prefix & uniquifier).
            assert_eq!(
                resolve_tab_icon(TabIconInput {
                    name: &format!("devbox:{name}<2>"),
                    is_terminal: true,
                    ..Default::default()
                }),
                expected
            );
        }

        // Plain interactive shell terminal falls back to Terminal icon.
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "zsh · cargo test",
                is_terminal: true,
                ..Default::default()
            }),
            TabIcon::Terminal
        );
    }

    #[test]
    fn resolves_common_file_types_and_special_buffers() {
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "main.rs",
                major_mode: "rust",
                ..Default::default()
            }),
            TabIcon::Rust
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "app.tsx<2>",
                major_mode: "tsx",
                ..Default::default()
            }),
            TabIcon::TypeScript
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "init.scm",
                major_mode: "scheme",
                ..Default::default()
            }),
            TabIcon::Scheme
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "Cargo.toml",
                ..Default::default()
            }),
            TabIcon::Config
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "data.csv",
                is_grid: true,
                ..Default::default()
            }),
            TabIcon::Grid
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "firmware.bin",
                is_hex: true,
                ..Default::default()
            }),
            TabIcon::Hex
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "*magit*",
                special_mode: Some("magit-status"),
                ..Default::default()
            }),
            TabIcon::Git
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "*dired*",
                special_mode: Some("dired-mode"),
                ..Default::default()
            }),
            TabIcon::Folder
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "*scratch*",
                major_mode: "scheme",
                ..Default::default()
            }),
            TabIcon::Macros
        );
        assert_eq!(
            resolve_tab_icon(TabIconInput {
                name: "[No Name]",
                major_mode: "fundamental",
                ..Default::default()
            }),
            TabIcon::File
        );
    }
}
