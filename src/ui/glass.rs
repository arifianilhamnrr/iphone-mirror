// language: Rust, file: src/ui/glass.rs
//! Shared Liquid Glass optical engine, typography, and vector UI primitives.
//!
//! Translates the optical model from `DESIGN.md` (Regular / Clear / Prominent / Chrome materials,
//! SDF bevel refraction with inverse-power falloff, per-channel chromatic dispersion, non-linear
//! vibrancy saturation, adaptive luminance tinting, dual-lobe directional rim specular, liquid press
//! bulge, and smooth-min SDF merge) into pure Rust for both the Launcher and Mirror Toolbar/HUD.

use ab_glyph_rasterizer::{point, Rasterizer};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, env, fs, path::PathBuf, sync::Arc};
use ttf_parser::{Face, OutlineBuilder};

// ============================================================================
// Design Tokens & Material Configuration (`DESIGN.md` §2–§4)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GlassQuality {
    #[default]
    Full,
    Lite,
    Off,
}

impl GlassQuality {
    pub fn from_env_or(default: Self) -> Self {
        match env::var("IPHONE_MIRROR_GLASS")
            .ok()
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("full") => Self::Full,
            Some("lite") => Self::Lite,
            Some("off") | Some("chrome") => Self::Off,
            _ => default,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Full => "Full",
            Self::Lite => "Lite",
            Self::Off => "Off",
        }
    }

    pub fn cycle(self) -> Self {
        match self {
            Self::Full => Self::Lite,
            Self::Lite => Self::Off,
            Self::Off => Self::Full,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorRgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl ColorRgba {
    pub const fn rgba(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    pub const fn rgb(r: f32, g: f32, b: f32) -> Self {
        Self { r, g, b, a: 1.0 }
    }

    pub const fn white(a: f32) -> Self {
        Self {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a,
        }
    }

    pub fn with_alpha(self, alpha: f32) -> Self {
        Self {
            a: (self.a * alpha).clamp(0.0, 1.0),
            ..self
        }
    }

    pub fn lerp(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        Self {
            r: self.r + (other.r - self.r) * t,
            g: self.g + (other.g - self.g) * t,
            b: self.b + (other.b - self.b) * t,
            a: self.a + (other.a - self.a) * t,
        }
    }

    pub fn to_argb(self) -> u32 {
        let a = (self.a.clamp(0.0, 1.0) * 255.0).round() as u32;
        let r = (self.r.clamp(0.0, 1.0) * 255.0).round() as u32;
        let g = (self.g.clamp(0.0, 1.0) * 255.0).round() as u32;
        let b = (self.b.clamp(0.0, 1.0) * 255.0).round() as u32;
        (a << 24) | (r << 16) | (g << 8) | b
    }

    pub fn to_xrgb(self) -> u32 {
        self.with_alpha(1.0).to_argb() | 0xFF00_0000
    }

    pub fn from_argb(px: u32) -> Self {
        Self {
            a: ((px >> 24) & 0xFF) as f32 / 255.0,
            r: ((px >> 16) & 0xFF) as f32 / 255.0,
            g: ((px >> 8) & 0xFF) as f32 / 255.0,
            b: (px & 0xFF) as f32 / 255.0,
        }
    }

    /// Porter-Duff straight-alpha source-over blending (preserves destination alpha cleanly).
    pub fn blend_argb(dst: u32, src: Self) -> u32 {
        let sa = src.a.clamp(0.0, 1.0);
        if sa <= 0.001 {
            return dst;
        }
        let da = ((dst >> 24) & 0xFF) as f32 / 255.0;
        if sa >= 0.999 || da <= 0.001 {
            return src.to_argb();
        }
        let dr = ((dst >> 16) & 0xFF) as f32 / 255.0;
        let dg = ((dst >> 8) & 0xFF) as f32 / 255.0;
        let db = (dst & 0xFF) as f32 / 255.0;

        let out_a = (sa + da * (1.0 - sa)).clamp(0.0, 1.0);
        if out_a <= 0.001 {
            return 0;
        }
        let inv = da * (1.0 - sa);
        let r = ((src.r * sa + dr * inv) / out_a).clamp(0.0, 1.0);
        let g = ((src.g * sa + dg * inv) / out_a).clamp(0.0, 1.0);
        let b = ((src.b * sa + db * inv) / out_a).clamp(0.0, 1.0);
        Self::rgba(r, g, b, out_a).to_argb()
    }
}

pub mod palette {
    use super::ColorRgba;

    pub const ABYSS_INK: ColorRgba = ColorRgba::rgb(
        0x0E as f32 / 255.0,
        0x10 as f32 / 255.0,
        0x16 as f32 / 255.0,
    );
    pub const DEEP_SLATE: ColorRgba = ColorRgba::rgb(
        0x14 as f32 / 255.0,
        0x18 as f32 / 255.0,
        0x21 as f32 / 255.0,
    );
    pub const TIDE_ORB: ColorRgba = ColorRgba::rgba(
        0x3E as f32 / 255.0,
        0x6F as f32 / 255.0,
        0xA8 as f32 / 255.0,
        0.22,
    );
    pub const DUSK_ORB: ColorRgba = ColorRgba::rgba(
        0x5B as f32 / 255.0,
        0x4E as f32 / 255.0,
        0x7A as f32 / 255.0,
        0.14,
    );

    pub const CHROME_BODY: ColorRgba = ColorRgba::rgba(
        0x1A as f32 / 255.0,
        0x1E as f32 / 255.0,
        0x27 as f32 / 255.0,
        0.72,
    );
    pub const CONTACT_SHADOW: ColorRgba = ColorRgba::rgb(
        0x05 as f32 / 255.0,
        0x07 as f32 / 255.0,
        0x0B as f32 / 255.0,
    );

    pub const FROST: ColorRgba = ColorRgba::rgba(
        0xF4 as f32 / 255.0,
        0xF6 as f32 / 255.0,
        0xFA as f32 / 255.0,
        0.96,
    );
    pub const MIST: ColorRgba = ColorRgba::rgba(
        0xF4 as f32 / 255.0,
        0xF6 as f32 / 255.0,
        0xFA as f32 / 255.0,
        0.64,
    );
    pub const HAZE: ColorRgba = ColorRgba::rgba(
        0xF4 as f32 / 255.0,
        0xF6 as f32 / 255.0,
        0xFA as f32 / 255.0,
        0.40,
    );
    pub const INK_ON_BRIGHT: ColorRgba = ColorRgba::rgba(
        0x10 as f32 / 255.0,
        0x13 as f32 / 255.0,
        0x1A as f32 / 255.0,
        0.92,
    );

    pub const TIDE_BLUE: ColorRgba = ColorRgba::rgb(
        0x74 as f32 / 255.0,
        0xA9 as f32 / 255.0,
        0xE8 as f32 / 255.0,
    );
    pub const LIVE_MINT: ColorRgba = ColorRgba::rgb(
        0x6C as f32 / 255.0,
        0xCB as f32 / 255.0,
        0x9A as f32 / 255.0,
    );
    pub const SIGNAL_AMBER: ColorRgba = ColorRgba::rgb(
        0xE8 as f32 / 255.0,
        0xB6 as f32 / 255.0,
        0x6A as f32 / 255.0,
    );
    pub const EMBER_RED: ColorRgba = ColorRgba::rgb(
        0xE0 as f32 / 255.0,
        0x7A as f32 / 255.0,
        0x7A as f32 / 255.0,
    );
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GlassMaterial {
    Regular,
    Clear,
    Prominent(ColorRgba),
    Chrome,
}

#[derive(Debug, Clone, Copy)]
pub struct GlassOpticalParams {
    pub blur_radius: f32,
    pub bevel: f32,
    pub refract_px: f32,
    pub dispersion: f32,
    pub sat_factor: f32,
    pub spec_strength: f32,
    pub rim_band_max: f32,
    pub dim_amount: f32,
    pub adaptive_tint: bool,
    pub glass_tint: ColorRgba,
}

impl GlassMaterial {
    pub fn params(self) -> GlassOpticalParams {
        match self {
            Self::Regular => GlassOpticalParams {
                blur_radius: 18.0,
                bevel: 20.0,
                refract_px: 10.0,
                dispersion: 0.10,
                sat_factor: 1.35,
                spec_strength: 1.0,
                rim_band_max: 6.0,
                dim_amount: 0.0,
                adaptive_tint: true,
                glass_tint: ColorRgba::rgba(0.0, 0.0, 0.0, 0.0),
            },
            Self::Clear => GlassOpticalParams {
                blur_radius: 6.0,
                bevel: 14.0,
                refract_px: 8.0,
                dispersion: 0.14,
                sat_factor: 1.20,
                spec_strength: 1.2,
                rim_band_max: 4.0,
                dim_amount: 0.16,
                adaptive_tint: false,
                glass_tint: ColorRgba::rgba(0.0, 0.0, 0.0, 0.0),
            },
            Self::Prominent(tint) => GlassOpticalParams {
                blur_radius: 18.0,
                bevel: 20.0,
                refract_px: 12.0,
                dispersion: 0.10,
                sat_factor: 1.40,
                spec_strength: 1.0,
                rim_band_max: 6.0,
                dim_amount: 0.0,
                adaptive_tint: false,
                glass_tint: tint.with_alpha(if tint.a < 0.99 { tint.a } else { 0.55 }),
            },
            Self::Chrome => GlassOpticalParams {
                blur_radius: 0.0,
                bevel: 0.0,
                refract_px: 0.0,
                dispersion: 0.0,
                sat_factor: 1.0,
                spec_strength: 0.35,
                rim_band_max: 3.0,
                dim_amount: 0.0,
                adaptive_tint: false,
                glass_tint: palette::CHROME_BODY,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct GlassState {
    pub press: f32,
    pub hover: bool,
    pub touch_logical: Option<(f32, f32)>,
    pub quality: GlassQuality,
    /// Optional shadow override (set false on nested controls inside panels).
    pub shadow: bool,
    /// Optional adaptive-ink override: swaps Frost -> InkOnBright if mean backdrop luma > 0.62.
    pub high_contrast: bool,
}

impl GlassState {
    pub fn with_shadow(quality: GlassQuality, hover: bool) -> Self {
        Self {
            press: 0.0,
            hover,
            touch_logical: None,
            quality,
            shadow: true,
            high_contrast: false,
        }
    }

    pub fn nested(quality: GlassQuality, hover: bool, press: f32) -> Self {
        Self {
            press,
            hover,
            touch_logical: None,
            quality,
            shadow: false,
            high_contrast: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }

    pub fn inset(&self, d: f32) -> Self {
        Self {
            x: self.x + d,
            y: self.y + d,
            w: (self.w - 2.0 * d).max(0.0),
            h: (self.h - 2.0 * d).max(0.0),
        }
    }
}

// ============================================================================
// Pure Optical Math (`GlassLensRenderer.kt` + `DESIGN.md` §4)
// ============================================================================

/// Upper-left global normalized light vector `L = normalize(-0.55, -0.83)`.
pub const GLOBAL_LIGHT_X: f32 = -0.552_206;
pub const GLOBAL_LIGHT_Y: f32 = -0.833_707;

#[inline]
pub fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0).max(1e-6)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
pub fn pixel_luminance(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

#[inline]
pub fn rounded_rect_sdf(px: f32, py: f32, cx: f32, cy: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (hw - r);
    let qy = (py - cy).abs() - (hh - r);
    let out_x = qx.max(0.0);
    let out_y = qy.max(0.0);
    (out_x * out_x + out_y * out_y).sqrt() + qx.max(qy).min(0.0) - r
}

#[inline]
fn rounded_rect_sdf_grad(
    px: f32,
    py: f32,
    cx: f32,
    cy: f32,
    hw: f32,
    hh: f32,
    r: f32,
) -> (f32, f32, f32) {
    let dx = px - cx;
    let dy = py - cy;
    let sx = if dx >= 0.0 { 1.0 } else { -1.0 };
    let sy = if dy >= 0.0 { 1.0 } else { -1.0 };
    let qx = dx.abs() - (hw - r);
    let qy = dy.abs() - (hh - r);
    if qx > 0.0 && qy > 0.0 {
        let len = (qx * qx + qy * qy).sqrt();
        if len > 1e-4 {
            (len - r, sx * qx / len, sy * qy / len)
        } else {
            (-r, sx * 0.707_106_77, sy * 0.707_106_77)
        }
    } else if qx > 0.0 {
        (qx - r, sx, 0.0)
    } else if qy > 0.0 {
        (qy - r, 0.0, sy)
    } else {
        // Smooth transition across the 45-degree corner bisector inside the bevel.
        let edge_t = ((qx - qy) * 0.5 + 0.5).clamp(0.0, 1.0);
        let gx = sx * edge_t;
        let gy = sy * (1.0 - edge_t);
        let glen = (gx * gx + gy * gy).sqrt().max(1e-4);
        (qx.max(qy) - r, gx / glen, gy / glen)
    }
}

#[inline]
pub fn smin_poly(a: f32, b: f32, k: f32) -> f32 {
    if k <= 0.001 {
        return a.min(b);
    }
    let h = (0.5 + 0.5 * (b - a) / k).clamp(0.0, 1.0);
    let mix_val = b + (a - b) * h;
    mix_val - k * h * (1.0 - h)
}

#[inline]
pub fn bevel_slope(d: f32, bevel: f32, falloff: f32) -> f32 {
    let t = (-d / bevel.max(1.0)).clamp(0.0, 1.0);
    if (falloff - 2.0).abs() < 1e-4 {
        let inv = 1.0 + 4.0 * t;
        let raw = (1.0 / (inv * inv) - 0.04) * (1.0 / 0.96);
        raw.clamp(0.0, 1.0)
    } else if falloff > 0.001 {
        let g_b = 5.0_f32.powf(-falloff);
        let raw = ((1.0 + 4.0 * t).powf(-falloff) - g_b) / (1.0 - g_b);
        raw.clamp(0.0, 1.0)
    } else {
        let edge = 1.0 - t;
        edge * edge
    }
}

#[inline]
pub fn vibrancy_saturate(c: [f32; 3], sat_factor: f32) -> [f32; 3] {
    let lum = pixel_luminance(c);
    let amount = if sat_factor <= 1.0 {
        sat_factor
    } else {
        let max_c = c[0].max(c[1]).max(c[2]);
        let min_c = c[0].min(c[1]).min(c[2]);
        let sat_now = max_c - min_c;
        let t_room = ((sat_now - 0.2) * (1.0 / 0.65)).clamp(0.0, 1.0);
        let room = 1.0 - t_room * t_room * (3.0 - 2.0 * t_room);
        let t_hl = ((lum - 0.75) * (1.0 / 0.23)).clamp(0.0, 1.0);
        let hl = 1.0 - t_hl * t_hl * (3.0 - 2.0 * t_hl);
        1.0 + (sat_factor - 1.0) * (0.3 + 0.7 * room * hl)
    };
    [
        (lum + (c[0] - lum) * amount).clamp(0.0, 1.0),
        (lum + (c[1] - lum) * amount).clamp(0.0, 1.0),
        (lum + (c[2] - lum) * amount).clamp(0.0, 1.0),
    ]
}

#[inline]
pub fn adaptive_tint_pixel(c: [f32; 3]) -> ([f32; 3], f32) {
    let lum = pixel_luminance(c);
    let t = ((lum - 0.35) * 2.5).clamp(0.0, 1.0);
    let e = t * t * (3.0 - 2.0 * t);
    let target = 1.0 - e;
    let alpha = 0.14 + 0.08 * e;
    let out = [
        c[0] + (target - c[0]) * alpha,
        c[1] + (target - c[1]) * alpha,
        c[2] + (target - c[2]) * alpha,
    ];
    (out, lum)
}

#[inline]
pub fn prominent_tint_pixel(c: [f32; 3], tint: ColorRgba) -> [f32; 3] {
    if tint.a <= 0.002 {
        return c;
    }
    let lum = pixel_luminance(c);
    let absorb = [
        c[0] * (1.0 + (tint.r - 1.0) * 0.85),
        c[1] * (1.0 + (tint.g - 1.0) * 0.85),
        c[2] * (1.0 + (tint.b - 1.0) * 0.85),
    ];
    let scatter_s = 0.38 * (1.0 - lum);
    let tinted = [
        (absorb[0] + tint.r * scatter_s).clamp(0.0, 1.0),
        (absorb[1] + tint.g * scatter_s).clamp(0.0, 1.0),
        (absorb[2] + tint.b * scatter_s).clamp(0.0, 1.0),
    ];
    let a = tint.a.clamp(0.0, 1.0);
    [
        c[0] + (tinted[0] - c[0]) * a,
        c[1] + (tinted[1] - c[1]) * a,
        c[2] + (tinted[2] - c[2]) * a,
    ]
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub fn dual_lobe_specular(
    d: f32,
    nx: f32,
    ny: f32,
    light_x: f32,
    light_y: f32,
    bevel: f32,
    rim_band_max: f32,
    spec_strength: f32,
    press: f32,
    cov: f32,
) -> f32 {
    let facing = nx * (-light_x) + ny * (-light_y);
    let f = facing.max(0.0);
    let f2 = f * f;
    let lobe_f = f2 * f2 * f.sqrt();
    let b = (-facing).max(0.0);
    let b2 = b * b;
    let lobe_b = b2 * b2 * b.sqrt();
    let band_w = (bevel * 0.3).clamp(2.0, rim_band_max.max(2.0));
    let glow_in = ((-d - 1.0) / 2.0).clamp(0.0, 1.0);
    let gd = (1.0 - (-d - 3.0) / band_w).clamp(0.0, 1.0);
    let glow_decay = gd * gd.sqrt();
    let glow = glow_in * glow_decay * cov;
    let hair = (1.0 - (d + 1.0).abs() / 2.0).clamp(0.0, 1.0) * cov;
    (hair * 0.70 * (lobe_f + lobe_b) + glow * 0.10 * lobe_f) * spec_strength * (1.0 - 0.35 * press)
}

#[inline]
fn shade_glass_rgb(mut col: [f32; 3], params: &GlassOpticalParams, is_clear: bool) -> [f32; 3] {
    col = vibrancy_saturate(col, params.sat_factor);
    if params.adaptive_tint {
        col = adaptive_tint_pixel(col).0;
    } else if is_clear {
        col = [
            col[0] + (1.0 - col[0]) * 0.08,
            col[1] + (1.0 - col[1]) * 0.08,
            col[2] + (1.0 - col[2]) * 0.08,
        ];
    }
    if params.dim_amount > 0.0 {
        let k = 1.0 - params.dim_amount;
        col = [col[0] * k, col[1] * k, col[2] * k];
    }
    if params.glass_tint.a > 0.002 {
        col = prominent_tint_pixel(col, params.glass_tint);
    }
    col
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn safe_interior_box(
    x0: f32,
    y0: f32,
    w: f32,
    h: f32,
    inset: f32,
    min_x: i32,
    max_x: i32,
    min_y: i32,
    max_y: i32,
) -> Option<(i32, i32, i32, i32)> {
    let sx0 = ((x0 + inset).ceil() as i32).max(min_x);
    let sx1 = ((x0 + w - inset).floor() as i32).min(max_x);
    let sy0 = ((y0 + inset).ceil() as i32).max(min_y);
    let sy1 = ((y0 + h - inset).floor() as i32).min(max_y);
    if sx0 <= sx1 && sy0 <= sy1 {
        Some((sx0, sx1, sy0, sy1))
    } else {
        None
    }
}

#[inline]
fn hover_leaned_light(rect: Rect, touch_logical: Option<(f32, f32)>, hover: bool) -> (f32, f32) {
    if !hover {
        return (GLOBAL_LIGHT_X, GLOBAL_LIGHT_Y);
    }
    let Some((tx, ty)) = touch_logical else {
        return (GLOBAL_LIGHT_X, GLOBAL_LIGHT_Y);
    };
    let dx = (tx - (rect.x + rect.w * 0.5)) / (rect.w * 0.5).max(1.0);
    let dy = (ty - (rect.y + rect.h * 0.5)) / (rect.h * 0.5).max(1.0);
    let lx = GLOBAL_LIGHT_X - dx * 0.12;
    let ly = GLOBAL_LIGHT_Y - dy * 0.12;
    let len = (lx * lx + ly * ly).sqrt().max(1e-5);
    (lx / len, ly / len)
}

// ============================================================================
// Fast Separable Box Blur & Sub-Pixel Sampling
// ============================================================================

#[derive(Clone)]
pub struct BlurBuffer {
    pub width: usize,
    pub height: usize,
    pub scale_div: f32,
    pub pixels: Vec<u32>,
}

impl BlurBuffer {
    pub fn empty() -> Self {
        Self {
            width: 0,
            height: 0,
            scale_div: 1.0,
            pixels: Vec::new(),
        }
    }

    pub fn from_region_blur(
        src: &[u32],
        src_w: usize,
        src_h: usize,
        region: (usize, usize, usize, usize),
        downscale: usize,
        blur_radius_px: usize,
    ) -> Self {
        let (rx, ry, rw, rh) = region;
        if src_w == 0 || src_h == 0 || rw == 0 || rh == 0 {
            return Self::empty();
        }
        let div = downscale.max(1);
        let bw = rw.div_ceil(div).max(1);
        let bh = rh.div_ceil(div).max(1);
        let mut small = vec![0u32; bw * bh];
        for sy in 0..bh {
            let py = (ry + sy * div + div / 2).min(src_h - 1);
            let row_off = py * src_w;
            for sx in 0..bw {
                let px = (rx + sx * div + div / 2).min(src_w - 1);
                small[sy * bw + sx] = src[row_off + px];
            }
        }
        let r = (blur_radius_px / div).clamp(1, 24);
        let mut tmp = vec![0u32; bw * bh];
        for _ in 0..3 {
            box_blur_h(&small, &mut tmp, bw, bh, r);
            box_blur_v(&tmp, &mut small, bw, bh, r);
        }
        Self {
            width: bw,
            height: bh,
            scale_div: div as f32,
            pixels: small,
        }
    }

    #[inline]
    pub fn sample_bilinear(&self, x: f32, y: f32) -> [f32; 3] {
        sample_xrgb_bilinear(&self.pixels, self.width, self.height, x, y)
    }

    #[inline]
    fn sample_row_y(&self, y: f32) -> (usize, usize, f32, f32) {
        if self.height == 0 || self.pixels.is_empty() {
            return (0, 0, 0.0, 1.0);
        }
        let fy = y.clamp(0.0, (self.height - 1) as f32);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(self.height - 1);
        let ty = fy - y0 as f32;
        (y0 * self.width, y1 * self.width, ty, 1.0 - ty)
    }
}

#[inline]
pub fn sample_xrgb_bilinear(buf: &[u32], w: usize, h: usize, x: f32, y: f32) -> [f32; 3] {
    if w == 0 || h == 0 || buf.is_empty() {
        return [0.06, 0.07, 0.09];
    }
    let fx = x.clamp(0.0, (w - 1) as f32);
    let fy = y.clamp(0.0, (h - 1) as f32);
    let x0 = fx.floor() as usize;
    let y0 = fy.floor() as usize;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;

    let p00 = buf[y0 * w + x0];
    let p10 = buf[y0 * w + x1];
    let p01 = buf[y1 * w + x0];
    let p11 = buf[y1 * w + x1];

    let unpack = |p: u32| -> [f32; 3] {
        [
            ((p >> 16) & 0xFF) as f32 / 255.0,
            ((p >> 8) & 0xFF) as f32 / 255.0,
            (p & 0xFF) as f32 / 255.0,
        ]
    };
    let c00 = unpack(p00);
    let c10 = unpack(p10);
    let c01 = unpack(p01);
    let c11 = unpack(p11);

    let inv_tx = 1.0 - tx;
    let inv_ty = 1.0 - ty;
    let w00 = inv_tx * inv_ty;
    let w10 = tx * inv_ty;
    let w01 = inv_tx * ty;
    let w11 = tx * ty;
    [
        c00[0] * w00 + c10[0] * w10 + c01[0] * w01 + c11[0] * w11,
        c00[1] * w00 + c10[1] * w10 + c01[1] * w01 + c11[1] * w11,
        c00[2] * w00 + c10[2] * w10 + c01[2] * w01 + c11[2] * w11,
    ]
}

fn box_blur_h(src: &[u32], dst: &mut [u32], w: usize, h: usize, r: usize) {
    let win = (2 * r + 1) as u32;
    for y in 0..h {
        let row = &src[y * w..(y + 1) * w];
        let out = &mut dst[y * w..(y + 1) * w];
        let mut sr = 0u32;
        let mut sg = 0u32;
        let mut sb = 0u32;
        for dx in -(r as isize)..=(r as isize) {
            let p = row[dx.clamp(0, w as isize - 1) as usize];
            sr += (p >> 16) & 0xFF;
            sg += (p >> 8) & 0xFF;
            sb += p & 0xFF;
        }
        for (x, out_px) in out.iter_mut().enumerate() {
            *out_px = 0xFF00_0000 | ((sr / win) << 16) | ((sg / win) << 8) | (sb / win);
            let old_idx = (x as isize - r as isize).max(0) as usize;
            let new_idx = (x + r + 1).min(w - 1);
            let old_p = row[old_idx];
            let new_p = row[new_idx];
            sr = sr + ((new_p >> 16) & 0xFF) - ((old_p >> 16) & 0xFF);
            sg = sg + ((new_p >> 8) & 0xFF) - ((old_p >> 8) & 0xFF);
            sb = sb + (new_p & 0xFF) - (old_p & 0xFF);
        }
    }
}

fn box_blur_v(src: &[u32], dst: &mut [u32], w: usize, h: usize, r: usize) {
    let win = (2 * r + 1) as u32;
    for x in 0..w {
        let mut sr = 0u32;
        let mut sg = 0u32;
        let mut sb = 0u32;
        for dy in -(r as isize)..=(r as isize) {
            let py = dy.clamp(0, h as isize - 1) as usize;
            let p = src[py * w + x];
            sr += (p >> 16) & 0xFF;
            sg += (p >> 8) & 0xFF;
            sb += p & 0xFF;
        }
        for y in 0..h {
            dst[y * w + x] = 0xFF00_0000 | ((sr / win) << 16) | ((sg / win) << 8) | (sb / win);
            let old_y = (y as isize - r as isize).max(0) as usize;
            let new_y = (y + r + 1).min(h - 1);
            let old_p = src[old_y * w + x];
            let new_p = src[new_y * w + x];
            sr = sr + ((new_p >> 16) & 0xFF) - ((old_p >> 16) & 0xFF);
            sg = sg + ((new_p >> 8) & 0xFF) - ((old_p >> 8) & 0xFF);
            sb = sb + (new_p & 0xFF) - (old_p & 0xFF);
        }
    }
}

/// Cached ambient backdrop + blurred quarter-res mirror for instant launcher redraws.
pub struct BackdropCache {
    pub width: usize,
    pub height: usize,
    pub scale_q100: u32,
    pub raw: Vec<u32>,
    pub blur: Arc<BlurBuffer>,
}

impl Default for BackdropCache {
    fn default() -> Self {
        Self::new()
    }
}

impl BackdropCache {
    pub fn new() -> Self {
        Self {
            width: 0,
            height: 0,
            scale_q100: 0,
            raw: Vec::new(),
            blur: Arc::new(BlurBuffer::empty()),
        }
    }

    pub fn ensure(&mut self, width: usize, height: usize, scale: f32) {
        let scale_q = (scale * 100.0).round() as u32;
        if self.width == width && self.height == height && self.scale_q100 == scale_q {
            return;
        }
        self.width = width;
        self.height = height;
        self.scale_q100 = scale_q;
        self.raw.resize(width * height, 0xFF0E_1016);

        let w = width as f32;
        let h = height as f32;
        let tide_cx = w * 0.74;
        let tide_cy = h * 0.24;
        let tide_r = (w.max(h) * 0.56).max(1.0);
        let dusk_cx = w * 0.22;
        let dusk_cy = h * 0.78;
        let dusk_r = (w.max(h) * 0.52).max(1.0);

        for y in 0..height {
            let ty = y as f32 / h.max(1.0);
            let row = &mut self.raw[y * width..(y + 1) * width];
            for (x, pixel) in row.iter_mut().enumerate() {
                let tx = x as f32 / w.max(1.0);
                let mut c = palette::ABYSS_INK
                    .lerp(palette::DEEP_SLATE, (tx * 0.45 + ty * 0.55).clamp(0.0, 1.0));

                let tdx = x as f32 - tide_cx;
                let tdy = y as f32 - tide_cy;
                let tdist = (tdx * tdx + tdy * tdy).sqrt();
                if tdist < tide_r {
                    let g = (1.0 - tdist / tide_r).powi(2) * palette::TIDE_ORB.a;
                    c.r += palette::TIDE_ORB.r * g;
                    c.g += palette::TIDE_ORB.g * g;
                    c.b += palette::TIDE_ORB.b * g;
                }

                let ddx = x as f32 - dusk_cx;
                let ddy = y as f32 - dusk_cy;
                let ddist = (ddx * ddx + ddy * ddy).sqrt();
                if ddist < dusk_r {
                    let g = (1.0 - ddist / dusk_r).powi(2) * palette::DUSK_ORB.a;
                    c.r += palette::DUSK_ORB.r * g;
                    c.g += palette::DUSK_ORB.g * g;
                    c.b += palette::DUSK_ORB.b * g;
                }

                // Static monochrome 1px grain (`#FFFFFF` @ 2.5%), baked once into cached backdrop.
                let mut hash =
                    ((x as u32).wrapping_mul(374_761_393)) ^ ((y as u32).wrapping_mul(668_265_263));
                hash = (hash ^ (hash >> 13)).wrapping_mul(1_274_126_177);
                let grain = (((hash ^ (hash >> 16)) & 0xFF) as f32 / 255.0 - 0.5) * 0.025;
                c.r = (c.r + grain).clamp(0.0, 1.0);
                c.g = (c.g + grain).clamp(0.0, 1.0);
                c.b = (c.b + grain).clamp(0.0, 1.0);

                *pixel = c.to_xrgb();
            }
        }

        let blur_px = (18.0 * scale).round() as usize;
        let downscale = if width.max(height) >= 960 { 6 } else { 4 };
        self.blur = Arc::new(BlurBuffer::from_region_blur(
            &self.raw,
            width,
            height,
            (0, 0, width, height),
            downscale,
            blur_px,
        ));
    }
}

// ============================================================================
// Pure-Rust Font Loader & Glyph Cache (Sans Regular/Bold + Mono)
// ============================================================================

struct RasterizedGlyph {
    width: usize,
    height: usize,
    offset_x: i32,
    offset_y: i32,
    advance_px: f32,
    bitmap: Vec<u8>,
}

struct ContourSink {
    rasterizer: Rasterizer,
    scale: f32,
    x_shift: f32,
    y_shift: f32,
    start: ab_glyph_rasterizer::Point,
    last: ab_glyph_rasterizer::Point,
    has_point: bool,
}

impl ContourSink {
    fn map(&self, x: f32, y: f32) -> ab_glyph_rasterizer::Point {
        point(x * self.scale + self.x_shift, self.y_shift - y * self.scale)
    }
}

impl OutlineBuilder for ContourSink {
    fn move_to(&mut self, x: f32, y: f32) {
        let p = self.map(x, y);
        self.start = p;
        self.last = p;
        self.has_point = true;
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.map(x, y);
        if self.has_point {
            self.rasterizer.draw_line(self.last, p);
        }
        self.last = p;
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let p1 = self.map(x1, y1);
        let p2 = self.map(x, y);
        if self.has_point {
            self.rasterizer.draw_quad(self.last, p1, p2);
        }
        self.last = p2;
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let p1 = self.map(x1, y1);
        let p2 = self.map(x2, y2);
        let p3 = self.map(x, y);
        if self.has_point {
            self.rasterizer.draw_cubic(self.last, p1, p2, p3);
        }
        self.last = p3;
    }

    fn close(&mut self) {
        if self.has_point && (self.last.x != self.start.x || self.last.y != self.start.y) {
            self.rasterizer.draw_line(self.last, self.start);
        }
        self.last = self.start;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontFaceKind {
    Regular,
    Bold,
    Mono,
}

pub struct FontRenderer {
    regular_data: Option<Vec<u8>>,
    bold_data: Option<Vec<u8>>,
    mono_data: Option<Vec<u8>>,
    cache: HashMap<(char, u16, FontFaceKind), Arc<RasterizedGlyph>>,
}

impl Default for FontRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl FontRenderer {
    pub fn new() -> Self {
        let regular_data = Self::load_font_bytes(FontFaceKind::Regular);
        let bold_data = Self::load_font_bytes(FontFaceKind::Bold).or_else(|| regular_data.clone());
        let mono_data = Self::load_font_bytes(FontFaceKind::Mono).or_else(|| regular_data.clone());
        Self {
            regular_data,
            bold_data,
            mono_data,
            cache: HashMap::new(),
        }
    }

    fn load_font_bytes(kind: FontFaceKind) -> Option<Vec<u8>> {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(home) = env::var_os("HOME") {
            let user_fonts = PathBuf::from(home).join(".local/share/fonts");
            match kind {
                FontFaceKind::Bold => {
                    candidates.push(user_fonts.join("SF-Pro-Display-Semibold.otf"));
                    candidates.push(user_fonts.join("SF-Pro-Display-Bold.otf"));
                    candidates.push(user_fonts.join("SF-Pro-Text-Semibold.otf"));
                    candidates.push(user_fonts.join("NotoSans-Bold.ttf"));
                }
                FontFaceKind::Regular => {
                    candidates.push(user_fonts.join("SF-Pro-Display-Regular.otf"));
                    candidates.push(user_fonts.join("SF-Pro-Text-Regular.otf"));
                    candidates.push(user_fonts.join("NotoSans-Regular.ttf"));
                }
                FontFaceKind::Mono => {
                    candidates.push(user_fonts.join("SF-Mono-Medium.otf"));
                    candidates.push(user_fonts.join("SF-Mono-Regular.otf"));
                    candidates.push(user_fonts.join("JetBrainsMono-Medium.ttf"));
                }
            }
        }

        #[cfg(target_os = "macos")]
        {
            let mac_paths = match kind {
                FontFaceKind::Bold => [
                    "/System/Library/Fonts/SFNS.ttf",
                    "/System/Library/Fonts/SFNSDisplay.ttf",
                    "/System/Library/Fonts/HelveticaNeue.ttc",
                ],
                FontFaceKind::Regular => [
                    "/System/Library/Fonts/SFNS.ttf",
                    "/System/Library/Fonts/SFNSDisplay.ttf",
                    "/System/Library/Fonts/HelveticaNeue.ttc",
                ],
                FontFaceKind::Mono => [
                    "/System/Library/Fonts/SFNSMono.ttf",
                    "/System/Library/Fonts/Menlo.ttc",
                    "/System/Library/Fonts/Monaco.ttf",
                ],
            };
            for p in mac_paths {
                candidates.push(PathBuf::from(p));
            }
        }

        #[cfg(not(target_os = "macos"))]
        {
            if let Some(fc_path) = Self::fc_match_path(kind) {
                if !fc_path.to_string_lossy().contains("Inter") {
                    candidates.push(fc_path);
                }
            }
            let system_paths = match kind {
                FontFaceKind::Bold => [
                    "/usr/share/fonts/noto/NotoSans-Bold.ttf",
                    "/usr/share/fonts/truetype/noto/NotoSans-Bold.ttf",
                    "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf",
                    "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
                    "/usr/share/fonts/Adwaita/AdwaitaSans-Regular.ttf",
                    "/usr/share/fonts/TTF/DejaVuSans.ttf",
                ],
                FontFaceKind::Regular => [
                    "/usr/share/fonts/noto/NotoSans-Regular.ttf",
                    "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
                    "/usr/share/fonts/Adwaita/AdwaitaSans-Regular.ttf",
                    "/usr/share/fonts/TTF/DejaVuSans.ttf",
                    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
                    "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
                ],
                FontFaceKind::Mono => [
                    "/usr/share/fonts/TTF/JetBrainsMono-Medium.ttf",
                    "/usr/share/fonts/TTF/JetBrainsMono-Regular.ttf",
                    "/usr/share/fonts/truetype/jetbrains-mono/JetBrainsMono-Regular.ttf",
                    "/usr/share/fonts/Adwaita/AdwaitaMono-Regular.ttf",
                    "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
                    "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
                ],
            };
            for p in system_paths {
                candidates.push(PathBuf::from(p));
            }
            if let Some(home) = env::var_os("HOME") {
                let user_fonts = PathBuf::from(home).join(".local/share/fonts");
                match kind {
                    FontFaceKind::Bold => candidates.push(user_fonts.join("Inter-SemiBold.ttf")),
                    FontFaceKind::Regular => candidates.push(user_fonts.join("Inter-Regular.ttf")),
                    FontFaceKind::Mono => {}
                }
            }
        }

        for path in candidates {
            if let Ok(bytes) = fs::read(&path) {
                if Face::parse(&bytes, 0).is_ok() {
                    return Some(bytes);
                }
            }
        }
        None
    }

    #[cfg(not(target_os = "macos"))]
    fn fc_match_path(kind: FontFaceKind) -> Option<PathBuf> {
        let pattern = match kind {
            FontFaceKind::Bold => "sans-serif:weight=bold",
            FontFaceKind::Regular => "sans-serif",
            FontFaceKind::Mono => "monospace:weight=medium",
        };
        let output = std::process::Command::new("fc-match")
            .args(["-f", "%{file}", pattern])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let s = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if s.is_empty() {
            None
        } else {
            Some(PathBuf::from(s))
        }
    }

    fn get_glyph(
        &mut self,
        ch: char,
        px_size: f32,
        kind: FontFaceKind,
    ) -> Option<Arc<RasterizedGlyph>> {
        let key_px = px_size.round().clamp(6.0, 200.0) as u16;
        let key = (ch, key_px, kind);
        if let Some(cached) = self.cache.get(&key) {
            return Some(cached.clone());
        }
        let data = match kind {
            FontFaceKind::Bold => self.bold_data.as_deref(),
            FontFaceKind::Regular => self.regular_data.as_deref(),
            FontFaceKind::Mono => self.mono_data.as_deref(),
        }?;
        let face = Face::parse(data, 0).ok()?;
        let units_per_em = face.units_per_em() as f32;
        if units_per_em <= 0.0 {
            return None;
        }
        let scale = (key_px as f32) / units_per_em;
        let glyph_id = face.glyph_index(ch).or_else(|| face.glyph_index('?'))?;
        let advance_px = face
            .glyph_hor_advance(glyph_id)
            .map(|a| a as f32 * scale)
            .unwrap_or(key_px as f32 * 0.5);

        let Some(bbox) = face.glyph_bounding_box(glyph_id) else {
            let empty = Arc::new(RasterizedGlyph {
                width: 0,
                height: 0,
                offset_x: 0,
                offset_y: 0,
                advance_px,
                bitmap: Vec::new(),
            });
            self.cache.insert(key, empty.clone());
            return Some(empty);
        };

        let min_x = (bbox.x_min as f32 * scale).floor() as i32;
        let max_x = (bbox.x_max as f32 * scale).ceil() as i32;
        let min_y = (-bbox.y_max as f32 * scale).floor() as i32;
        let max_y = (-bbox.y_min as f32 * scale).ceil() as i32;
        let width = ((max_x - min_x) + 2).max(1) as usize;
        let height = ((max_y - min_y) + 2).max(1) as usize;
        let x_shift = (-min_x + 1) as f32;
        let y_shift = (-min_y + 1) as f32;

        let mut sink = ContourSink {
            rasterizer: Rasterizer::new(width, height),
            scale,
            x_shift,
            y_shift,
            start: point(0.0, 0.0),
            last: point(0.0, 0.0),
            has_point: false,
        };
        let _ = face.outline_glyph(glyph_id, &mut sink);
        let mut bitmap = vec![0_u8; width * height];
        sink.rasterizer.for_each_pixel(|idx, alpha| {
            if idx < bitmap.len() {
                bitmap[idx] = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        });

        let glyph = Arc::new(RasterizedGlyph {
            width,
            height,
            offset_x: min_x - 1,
            offset_y: min_y - 1,
            advance_px,
            bitmap,
        });
        self.cache.insert(key, glyph.clone());
        Some(glyph)
    }

    pub fn measure_text_kind(&mut self, text: &str, px_size: f32, kind: FontFaceKind) -> f32 {
        let mut width = 0.0_f32;
        for ch in text.chars() {
            if let Some(g) = self.get_glyph(ch, px_size, kind) {
                width += g.advance_px;
            } else {
                width += px_size * 0.56;
            }
        }
        width
    }

    pub fn measure_text(&mut self, text: &str, px_size: f32, bold: bool) -> f32 {
        self.measure_text_kind(
            text,
            px_size,
            if bold {
                FontFaceKind::Bold
            } else {
                FontFaceKind::Regular
            },
        )
    }

    pub fn truncate_to_width(
        &mut self,
        text: &str,
        px_size: f32,
        bold: bool,
        max_w: f32,
    ) -> String {
        let kind = if bold {
            FontFaceKind::Bold
        } else {
            FontFaceKind::Regular
        };
        if self.measure_text_kind(text, px_size, kind) <= max_w {
            return text.to_string();
        }
        let ellipsis = "…";
        let ell_w = self.measure_text_kind(ellipsis, px_size, kind);
        let mut out = String::new();
        let mut w = 0.0;
        for ch in text.chars() {
            let cw = self
                .get_glyph(ch, px_size, kind)
                .map(|g| g.advance_px)
                .unwrap_or(px_size * 0.56);
            if w + cw + ell_w > max_w {
                break;
            }
            w += cw;
            out.push(ch);
        }
        out.push_str(ellipsis);
        out
    }

    pub fn wrap_lines(&mut self, text: &str, px_size: f32, bold: bool, max_w: f32) -> Vec<String> {
        let kind = if bold {
            FontFaceKind::Bold
        } else {
            FontFaceKind::Regular
        };
        let mut lines = Vec::new();
        let mut current = String::new();
        for word in text.split_whitespace() {
            let candidate = if current.is_empty() {
                word.to_string()
            } else {
                format!("{current} {word}")
            };
            if self.measure_text_kind(&candidate, px_size, kind) <= max_w || current.is_empty() {
                current = candidate;
            } else {
                lines.push(current);
                current = word.to_string();
            }
        }
        if !current.is_empty() {
            lines.push(current);
        }
        if lines.is_empty() {
            lines.push(String::new());
        }
        lines
    }
}

// ============================================================================
// Software 2D Anti-Aliased Canvas with Liquid Glass Optical Primitives
// ============================================================================

pub struct Canvas {
    pub width: usize,
    pub height: usize,
    pub scale: f32,
    pub pixels: Vec<u32>,
}

impl Canvas {
    pub fn new(width: usize, height: usize, scale: f32) -> Self {
        let w = width.max(1);
        let h = height.max(1);
        Self {
            width: w,
            height: h,
            scale: scale.max(0.5),
            pixels: vec![0xFF0E_1016; w * h],
        }
    }

    pub fn new_transparent(width: usize, height: usize, scale: f32) -> Self {
        let w = width.max(1);
        let h = height.max(1);
        Self {
            width: w,
            height: h,
            scale: scale.max(0.5),
            pixels: vec![0x0000_0000; w * h],
        }
    }

    pub fn ensure_size(&mut self, width: usize, height: usize, scale: f32) {
        let w = width.max(1);
        let h = height.max(1);
        self.scale = scale.max(0.5);
        if self.width != w || self.height != h || self.pixels.len() != w * h {
            self.width = w;
            self.height = h;
            self.pixels.resize(w * h, 0xFF0E_1016);
        }
    }

    pub fn from_backing(pixels: Vec<u32>, width: usize, height: usize, scale: f32) -> Self {
        let mut canvas = Self {
            width: 0,
            height: 0,
            scale: scale.max(0.5),
            pixels,
        };
        canvas.ensure_size(width, height, scale);
        canvas
    }

    pub fn from_backdrop(&mut self, cache: &BackdropCache) {
        self.ensure_size(cache.width, cache.height, self.scale);
        if cache.raw.len() == self.pixels.len() {
            self.pixels.copy_from_slice(&cache.raw);
        }
    }

    /// Exports ARGB pixels to straight BGRA8 bytes (`MTLPixelFormat::BGRA8Unorm` layout on little-endian).
    pub fn write_bgra8_bytes(&self, out: &mut Vec<u8>) {
        out.resize(self.pixels.len() * 4, 0);
        for (idx, &px) in self.pixels.iter().enumerate() {
            let o = idx * 4;
            out[o] = (px & 0xFF) as u8;
            out[o + 1] = ((px >> 8) & 0xFF) as u8;
            out[o + 2] = ((px >> 16) & 0xFF) as u8;
            out[o + 3] = ((px >> 24) & 0xFF) as u8;
        }
    }

    #[inline]
    pub fn blend_at(&mut self, px: i32, py: i32, color: ColorRgba) {
        if px < 0 || py < 0 || px >= self.width as i32 || py >= self.height as i32 {
            return;
        }
        let idx = (py as usize) * self.width + (px as usize);
        if let Some(dst) = self.pixels.get_mut(idx) {
            *dst = ColorRgba::blend_argb(*dst, color);
        }
    }

    pub fn fill_rounded_rect_gradient(
        &mut self,
        rect: Rect,
        radius: f32,
        top_left: ColorRgba,
        bottom_right: ColorRgba,
    ) {
        let s = self.scale;
        let x0 = rect.x * s;
        let y0 = rect.y * s;
        let w = rect.w * s;
        let h = rect.h * s;
        if w <= 0.5 || h <= 0.5 {
            return;
        }
        let r = (radius * s).min(w * 0.5).min(h * 0.5);
        let cx = x0 + w * 0.5;
        let cy = y0 + h * 0.5;
        let hw = w * 0.5;
        let hh = h * 0.5;

        let min_x = (x0.floor() as i32 - 1).max(0);
        let max_x = ((x0 + w).ceil() as i32 + 1).min(self.width as i32 - 1);
        let min_y = (y0.floor() as i32 - 1).max(0);
        let max_y = ((y0 + h).ceil() as i32 + 1).min(self.height as i32 - 1);
        let uniform = top_left.r == bottom_right.r
            && top_left.g == bottom_right.g
            && top_left.b == bottom_right.b
            && top_left.a == bottom_right.a;
        let safe = safe_interior_box(x0, y0, w, h, r.max(1.0) + 1.0, min_x, max_x, min_y, max_y);

        for py in min_y..=max_y {
            let fy = py as f32 + 0.5;
            let ty = ((fy - y0) / h).clamp(0.0, 1.0);
            let row_off = (py as usize) * self.width;
            let in_safe_y = safe.is_some_and(|(_, _, sy0, sy1)| py >= sy0 && py <= sy1);
            let mut px = min_x;
            while px <= max_x {
                if in_safe_y {
                    if let Some((sx0, sx1, _, _)) = safe {
                        if px == sx0 {
                            if uniform {
                                for ipx in sx0..=sx1 {
                                    let idx = row_off + ipx as usize;
                                    self.pixels[idx] =
                                        ColorRgba::blend_argb(self.pixels[idx], top_left);
                                }
                            } else {
                                for ipx in sx0..=sx1 {
                                    let tx = (((ipx as f32 + 0.5) - x0) / w).clamp(0.0, 1.0);
                                    let col = top_left.lerp(bottom_right, (tx + ty) * 0.5);
                                    let idx = row_off + ipx as usize;
                                    self.pixels[idx] = ColorRgba::blend_argb(self.pixels[idx], col);
                                }
                            }
                            px = sx1 + 1;
                            continue;
                        }
                    }
                }
                let fx = px as f32 + 0.5;
                let d = rounded_rect_sdf(fx, fy, cx, cy, hw, hh, r);
                if d < 0.75 {
                    let aa = (0.75 - d).clamp(0.0, 1.0);
                    let col = if uniform {
                        top_left.with_alpha(aa)
                    } else {
                        let tx = ((fx - x0) / w).clamp(0.0, 1.0);
                        top_left.lerp(bottom_right, (tx + ty) * 0.5).with_alpha(aa)
                    };
                    self.blend_at(px, py, col);
                }
                px += 1;
            }
        }
    }

    pub fn fill_rounded_rect(&mut self, rect: Rect, radius: f32, color: ColorRgba) {
        self.fill_rounded_rect_gradient(rect, radius, color, color);
    }

    pub fn stroke_rounded_rect_gradient(
        &mut self,
        rect: Rect,
        radius: f32,
        stroke_w: f32,
        top_left: ColorRgba,
        bottom_right: ColorRgba,
    ) {
        let s = self.scale;
        let x0 = rect.x * s;
        let y0 = rect.y * s;
        let w = rect.w * s;
        let h = rect.h * s;
        if w <= 0.5 || h <= 0.5 {
            return;
        }
        let r = (radius * s).min(w * 0.5).min(h * 0.5);
        let half_sw = (stroke_w * s).max(1.0) * 0.5;
        let cx = x0 + w * 0.5;
        let cy = y0 + h * 0.5;
        let hw = w * 0.5 - half_sw;
        let hh = h * 0.5 - half_sw;

        let min_x = (x0.floor() as i32 - 2).max(0);
        let max_x = ((x0 + w).ceil() as i32 + 2).min(self.width as i32 - 1);
        let min_y = (y0.floor() as i32 - 2).max(0);
        let max_y = ((y0 + h).ceil() as i32 + 2).min(self.height as i32 - 1);

        for py in min_y..=max_y {
            let fy = py as f32 + 0.5;
            let ty = ((fy - y0) / h).clamp(0.0, 1.0);
            for px in min_x..=max_x {
                let fx = px as f32 + 0.5;
                let d = rounded_rect_sdf(fx, fy, cx, cy, hw, hh, (r - half_sw).max(0.0));
                let edge_dist = d.abs() - half_sw;
                if edge_dist < 0.75 {
                    let aa = (0.75 - edge_dist).clamp(0.0, 1.0);
                    let tx = ((fx - x0) / w).clamp(0.0, 1.0);
                    let col = top_left.lerp(bottom_right, (tx + ty) * 0.5).with_alpha(aa);
                    self.blend_at(px, py, col);
                }
            }
        }
    }

    pub fn stroke_rounded_rect(
        &mut self,
        rect: Rect,
        radius: f32,
        stroke_w: f32,
        color: ColorRgba,
    ) {
        self.stroke_rounded_rect_gradient(rect, radius, stroke_w, color, color);
    }

    pub fn stroke_dashed_rounded_rect(
        &mut self,
        rect: Rect,
        radius: f32,
        stroke_w: f32,
        dash_px: f32,
        color: ColorRgba,
    ) {
        let s = self.scale;
        let x0 = rect.x * s;
        let y0 = rect.y * s;
        let w = rect.w * s;
        let h = rect.h * s;
        if w <= 1.0 || h <= 1.0 {
            return;
        }
        let r = (radius * s).min(w * 0.5).min(h * 0.5);
        let half_sw = (stroke_w * s).max(1.0) * 0.5;
        let cx = x0 + w * 0.5;
        let cy = y0 + h * 0.5;
        let hw = w * 0.5 - half_sw;
        let hh = h * 0.5 - half_sw;
        let period = (dash_px * s).max(4.0) * 2.0;

        let min_x = (x0.floor() as i32 - 2).max(0);
        let max_x = ((x0 + w).ceil() as i32 + 2).min(self.width as i32 - 1);
        let min_y = (y0.floor() as i32 - 2).max(0);
        let max_y = ((y0 + h).ceil() as i32 + 2).min(self.height as i32 - 1);

        for py in min_y..=max_y {
            let fy = py as f32 + 0.5;
            for px in min_x..=max_x {
                let fx = px as f32 + 0.5;
                let d = rounded_rect_sdf(fx, fy, cx, cy, hw, hh, (r - half_sw).max(0.0));
                let edge_dist = d.abs() - half_sw;
                if edge_dist < 0.75 {
                    let phase = ((fx - x0) + (fy - y0)).rem_euclid(period);
                    if phase < period * 0.5 {
                        let aa = (0.75 - edge_dist).clamp(0.0, 1.0);
                        self.blend_at(px, py, color.with_alpha(aa));
                    }
                }
            }
        }
    }

    /// Tinted contact shadow (`#05070B`) under floating Liquid Glass.
    pub fn draw_contact_shadow(&mut self, rect: Rect, radius: f32, spread: f32, opacity: f32) {
        let s = self.scale;
        let pad = spread * s;
        let x0 = rect.x * s;
        let y0 = (rect.y + 6.0) * s;
        let w = rect.w * s;
        let h = rect.h * s;
        let r = (radius * s).min(w * 0.5).min(h * 0.5);
        let cx = x0 + w * 0.5;
        let cy = y0 + h * 0.5;
        let hw = w * 0.5;
        let hh = h * 0.5;

        let min_x = ((x0 - pad).floor() as i32).max(0);
        let max_x = ((x0 + w + pad).ceil() as i32).min(self.width as i32 - 1);
        let min_y = ((y0 - pad).floor() as i32).max(0);
        let max_y = ((y0 + h + pad).ceil() as i32).min(self.height as i32 - 1);

        // Skip interior pixels where `d <= -1.0` to avoid millions of redundant SDF evaluations.
        let safe = safe_interior_box(x0, y0, w, h, r.max(2.0), min_x, max_x, min_y, max_y);
        let inv_pad = 1.0 / pad.max(1.0);
        for py in min_y..=max_y {
            let fy = py as f32 + 0.5;
            let in_safe_y = safe.is_some_and(|(_, _, sy0, sy1)| py >= sy0 && py <= sy1);
            let mut px = min_x;
            while px <= max_x {
                if in_safe_y {
                    if let Some((sx0, sx1, _, _)) = safe {
                        if px == sx0 {
                            px = sx1 + 1;
                            continue;
                        }
                    }
                }
                let fx = px as f32 + 0.5;
                let d = rounded_rect_sdf(fx, fy, cx, cy, hw, hh, r);
                if d > -1.0 && d < pad {
                    let t = (1.0 - d.max(0.0) * inv_pad).clamp(0.0, 1.0);
                    self.blend_at(px, py, palette::CONTACT_SHADOW.with_alpha(t * t * opacity));
                }
                px += 1;
            }
        }
    }

    /// Renders a Liquid Glass surface over `blur_sample`, returning `true` when the mean sampled
    /// backdrop luminance under this surface exceeds 0.62 (triggering InkOnBright swap).
    pub fn draw_liquid_glass(
        &mut self,
        rect: Rect,
        radius: f32,
        material: GlassMaterial,
        state: GlassState,
        blur_sample: Option<&BlurBuffer>,
    ) -> bool {
        let Some(blur) = blur_sample else {
            return self.draw_liquid_glass_impl(rect, radius, material, state, None);
        };
        let shifted = BlurOffsetSample {
            origin_x: 0.0,
            origin_y: 0.0,
            blur,
        };
        self.draw_liquid_glass_impl(rect, radius, material, state, Some(&shifted))
    }

    fn draw_liquid_glass_impl(
        &mut self,
        rect: Rect,
        radius: f32,
        material: GlassMaterial,
        state: GlassState,
        blur_opt: Option<&BlurOffsetSample<'_>>,
    ) -> bool {
        let effective_material = if state.quality == GlassQuality::Off || state.high_contrast {
            GlassMaterial::Chrome
        } else {
            material
        };
        let params = effective_material.params();
        let s = self.scale;
        let x0 = rect.x * s;
        let y0 = rect.y * s;
        let w = rect.w * s;
        let h = rect.h * s;
        if w <= 1.0 || h <= 1.0 {
            return false;
        }

        if state.shadow {
            let (spread, op) = match effective_material {
                GlassMaterial::Regular => (16.0, 0.28),
                GlassMaterial::Clear => (10.0, 0.26),
                GlassMaterial::Prominent(_) => (12.0, 0.30),
                GlassMaterial::Chrome => (12.0, 0.24),
            };
            self.draw_contact_shadow(rect, radius, spread, op);
        }

        if matches!(effective_material, GlassMaterial::Chrome) || blur_opt.is_none() {
            let fill = match effective_material {
                GlassMaterial::Chrome => palette::CHROME_BODY,
                GlassMaterial::Prominent(tint) => tint.with_alpha(0.76),
                GlassMaterial::Clear => ColorRgba::rgba(0.11, 0.14, 0.19, 0.66),
                GlassMaterial::Regular => ColorRgba::rgba(0.12, 0.14, 0.19, 0.72),
            };
            self.fill_rounded_rect(rect, radius, fill);
            if state.high_contrast {
                self.stroke_rounded_rect(rect, radius, 1.0, ColorRgba::white(0.35));
            } else {
                // Even without a live blur buffer, use directional dual-lobe rim specular.
                self.draw_directional_rim_only(
                    rect,
                    radius,
                    params.bevel.max(12.0),
                    params.rim_band_max,
                    if state.hover { 1.15 } else { 1.0 } * params.spec_strength,
                    state.press,
                );
            }
            return false;
        }

        let blur = blur_opt.expect("checked Some above");
        let is_clear = matches!(effective_material, GlassMaterial::Clear);
        let do_refract = state.quality == GlassQuality::Full;
        let r = (radius * s).min(w * 0.5).min(h * 0.5);
        let cx = x0 + w * 0.5;
        let cy = y0 + h * 0.5;
        let hw = w * 0.5;
        let hh = h * 0.5;

        let bevel_px = (params.bevel * s).min(hw).min(hh).max(2.0);
        let refract_px = if do_refract {
            params.refract_px * s * (1.0 + 0.6 * state.press)
        } else {
            0.0
        };
        let (lx, ly) = hover_leaned_light(rect, state.touch_logical, state.hover);
        let spec_boost = params.spec_strength * if state.hover { 1.15 } else { 1.0 };

        let sigma2 = (0.30 * hw.max(hh).max(1.0).powi(2)).max(1.0);
        let touch_px = state.touch_logical.map(|(tx, ty)| (tx * s, ty * s));

        let min_x = (x0.floor() as i32 - 1).max(0);
        let max_x = ((x0 + w).ceil() as i32 + 1).min(self.width as i32 - 1);
        let min_y = (y0.floor() as i32 - 1).max(0);
        let max_y = ((y0 + h).ceil() as i32 + 1).min(self.height as i32 - 1);

        let safe = safe_interior_box(
            x0,
            y0,
            w,
            h,
            r.max(bevel_px + 2.5) + 1.0,
            min_x,
            max_x,
            min_y,
            max_y,
        );
        let inv_div = 1.0 / blur.blur.scale_div.max(1.0);
        let bw = blur.blur.width;
        let x_lut: Vec<(usize, usize, f32)> = if let Some((sx0, sx1, _, _)) = safe {
            if bw > 0 && !blur.blur.pixels.is_empty() {
                let max_bx = bw - 1;
                (sx0..=sx1)
                    .map(|ipx| {
                        let fx_b = (((ipx as f32 + 0.5) - blur.origin_x) * inv_div)
                            .clamp(0.0, max_bx as f32);
                        let x0_b = fx_b.floor() as usize;
                        let x1_b = (x0_b + 1).min(max_bx);
                        (x0_b, x1_b, fx_b - x0_b as f32)
                    })
                    .collect()
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        let mut lum_sum = 0.0_f64;
        let mut lum_samples = 0_u64;

        for py in min_y..=max_y {
            let fy = py as f32 + 0.5;
            let row_off = (py as usize) * self.width;
            let in_safe_y = safe.is_some_and(|(_, _, sy0, sy1)| py >= sy0 && py <= sy1);
            let mut px = min_x;
            while px <= max_x {
                if in_safe_y {
                    if let Some((sx0, sx1, _, _)) = safe {
                        if px == sx0 {
                            if x_lut.is_empty() {
                                let fallback = [0.06_f32, 0.07, 0.09];
                                let shaded = shade_glass_rgb(fallback, &params, is_clear);
                                let packed =
                                    ColorRgba::rgba(shaded[0], shaded[1], shaded[2], 1.0).to_xrgb();
                                self.pixels[row_off + sx0 as usize..=row_off + sx1 as usize]
                                    .fill(packed);
                            } else {
                                let (by0, by1, ty, inv_ty) =
                                    blur.blur.sample_row_y((fy - blur.origin_y) * inv_div);
                                let b_row0 = &blur.blur.pixels[by0..by0 + bw];
                                let b_row1 = &blur.blur.pixels[by1..by1 + bw];
                                let dst_row = &mut self.pixels
                                    [row_off + sx0 as usize..=row_off + sx1 as usize];
                                const INV255: f32 = 1.0 / 255.0;
                                for (idx, &(x0_b, x1_b, tx)) in x_lut.iter().enumerate() {
                                    let ipx = sx0 + idx as i32;
                                    let inv_tx = 1.0 - tx;
                                    let p00 = b_row0[x0_b];
                                    let p10 = b_row0[x1_b];
                                    let p01 = b_row1[x0_b];
                                    let p11 = b_row1[x1_b];
                                    let w00 = inv_tx * inv_ty;
                                    let w10 = tx * inv_ty;
                                    let w01 = inv_tx * ty;
                                    let w11 = tx * ty;
                                    let raw = [
                                        (((p00 >> 16) & 0xFF) as f32 * w00
                                            + ((p10 >> 16) & 0xFF) as f32 * w10
                                            + ((p01 >> 16) & 0xFF) as f32 * w01
                                            + ((p11 >> 16) & 0xFF) as f32 * w11)
                                            * INV255,
                                        (((p00 >> 8) & 0xFF) as f32 * w00
                                            + ((p10 >> 8) & 0xFF) as f32 * w10
                                            + ((p01 >> 8) & 0xFF) as f32 * w01
                                            + ((p11 >> 8) & 0xFF) as f32 * w11)
                                            * INV255,
                                        ((p00 & 0xFF) as f32 * w00
                                            + (p10 & 0xFF) as f32 * w10
                                            + (p01 & 0xFF) as f32 * w01
                                            + (p11 & 0xFF) as f32 * w11)
                                            * INV255,
                                    ];
                                    if ((ipx + py) & 3) == 0 {
                                        lum_sum += pixel_luminance(raw) as f64;
                                        lum_samples += 1;
                                    }
                                    let shaded = shade_glass_rgb(raw, &params, is_clear);
                                    let rr = (shaded[0] * 255.0 + 0.5) as u32;
                                    let gg = (shaded[1] * 255.0 + 0.5) as u32;
                                    let bb = (shaded[2] * 255.0 + 0.5) as u32;
                                    dst_row[idx] = 0xFF00_0000 | (rr << 16) | (gg << 8) | bb;
                                }
                            }
                            px = sx1 + 1;
                            continue;
                        }
                    }
                }

                let fx = px as f32 + 0.5;
                let (d, nx, ny) = rounded_rect_sdf_grad(fx, fy, cx, cy, hw, hh, r);
                let cov = (0.5 - d / 1.5).clamp(0.0, 1.0);
                if cov <= 0.004 {
                    px += 1;
                    continue;
                }

                let in_bevel = -d < bevel_px + 2.0;
                let (mut col, spec) = if in_bevel {
                    let slope = if do_refract {
                        bevel_slope(d, bevel_px, 2.0)
                    } else {
                        0.0
                    };
                    let mut ox = -nx * slope * refract_px;
                    let mut oy = -ny * slope * refract_px;
                    if let (Some((tx, ty)), true) = (touch_px, state.press > 0.001) {
                        let dpx = fx - tx;
                        let dpy = fy - ty;
                        let tr = (dpx * dpx + dpy * dpy).sqrt();
                        if tr > 1.0 {
                            let bump = state.press * (-((tr * tr) / sigma2)).exp();
                            ox -= (dpx / tr) * (bump * refract_px * 0.5);
                            oy -= (dpy / tr) * (bump * refract_px * 0.5);
                        }
                    }
                    let c = if do_refract && slope > 0.001 && params.dispersion > 0.001 {
                        let disp = params.dispersion * slope;
                        let r_c = blur.sample(fx + ox * (1.0 - disp), fy + oy * (1.0 - disp))[0];
                        let g_c = blur.sample(fx + ox, fy + oy)[1];
                        let b_c = blur.sample(fx + ox * (1.0 + disp), fy + oy * (1.0 + disp))[2];
                        [r_c, g_c, b_c]
                    } else {
                        blur.sample(fx + ox, fy + oy)
                    };
                    let spec = dual_lobe_specular(
                        d,
                        nx,
                        ny,
                        lx,
                        ly,
                        bevel_px,
                        params.rim_band_max * s,
                        spec_boost,
                        state.press,
                        cov,
                    );
                    (c, spec)
                } else {
                    (blur.sample(fx, fy), 0.0)
                };

                if ((px + py) & 3) == 0 {
                    lum_sum += pixel_luminance(col) as f64;
                    lum_samples += 1;
                }
                col = shade_glass_rgb(col, &params, is_clear);
                col = [
                    (col[0] + spec).clamp(0.0, 1.0),
                    (col[1] + spec).clamp(0.0, 1.0),
                    (col[2] + spec).clamp(0.0, 1.0),
                ];

                self.blend_at(px, py, ColorRgba::rgba(col[0], col[1], col[2], cov));
                px += 1;
            }
        }

        lum_samples > 0 && (lum_sum / lum_samples as f64) > 0.62
    }

    /// Draws only the directional dual-lobe specular rim (used for rim-only phone silhouettes & Chrome fallback).
    pub fn draw_directional_rim_only(
        &mut self,
        rect: Rect,
        radius: f32,
        bevel: f32,
        rim_band_max: f32,
        spec_strength: f32,
        press: f32,
    ) {
        let s = self.scale;
        let x0 = rect.x * s;
        let y0 = rect.y * s;
        let w = rect.w * s;
        let h = rect.h * s;
        if w <= 1.0 || h <= 1.0 {
            return;
        }
        let r = (radius * s).min(w * 0.5).min(h * 0.5);
        let cx = x0 + w * 0.5;
        let cy = y0 + h * 0.5;
        let hw = w * 0.5;
        let hh = h * 0.5;
        let bevel_px = (bevel * s).min(hw).min(hh).max(2.0);
        let band_limit = bevel_px + 2.0;

        let min_x = (x0.floor() as i32 - 1).max(0);
        let max_x = ((x0 + w).ceil() as i32 + 1).min(self.width as i32 - 1);
        let min_y = (y0.floor() as i32 - 1).max(0);
        let max_y = ((y0 + h).ceil() as i32 + 1).min(self.height as i32 - 1);

        let safe = safe_interior_box(
            x0,
            y0,
            w,
            h,
            r.max(band_limit) + 1.0,
            min_x,
            max_x,
            min_y,
            max_y,
        );
        for py in min_y..=max_y {
            let fy = py as f32 + 0.5;
            let in_safe_y = safe.is_some_and(|(_, _, sy0, sy1)| py >= sy0 && py <= sy1);
            let mut px = min_x;
            while px <= max_x {
                if in_safe_y {
                    if let Some((sx0, sx1, _, _)) = safe {
                        if px == sx0 {
                            px = sx1 + 1;
                            continue;
                        }
                    }
                }
                let fx = px as f32 + 0.5;
                let (d, nx, ny) = rounded_rect_sdf_grad(fx, fy, cx, cy, hw, hh, r);
                let cov = (0.5 - d / 1.5).clamp(0.0, 1.0);
                if cov <= 0.004 || -d > band_limit {
                    px += 1;
                    continue;
                }
                let spec = dual_lobe_specular(
                    d,
                    nx,
                    ny,
                    GLOBAL_LIGHT_X,
                    GLOBAL_LIGHT_Y,
                    bevel_px,
                    rim_band_max * s,
                    spec_strength,
                    press,
                    cov,
                );
                if spec > 0.004 {
                    self.blend_at(px, py, ColorRgba::white(spec.clamp(0.0, 1.0)));
                }
                px += 1;
            }
        }
    }

    /// Liquid merge thumb + hover capsule rendered with polynomial smooth-min (`smin_poly`).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_liquid_merge_thumb(
        &mut self,
        thumb: Rect,
        secondary: Option<Rect>,
        radius: f32,
        merge_k: f32,
        material: GlassMaterial,
        state: GlassState,
        blur_sample: Option<&BlurBuffer>,
    ) {
        let Some(sec) = secondary else {
            self.draw_liquid_glass(thumb, radius, material, state, blur_sample);
            return;
        };
        let min_rx = thumb.x.min(sec.x) - merge_k;
        let min_ry = thumb.y.min(sec.y) - merge_k;
        let max_rx = (thumb.x + thumb.w).max(sec.x + sec.w) + merge_k;
        let max_ry = (thumb.y + thumb.h).max(sec.y + sec.h) + merge_k;
        let s = self.scale;
        let k_px = merge_k * s;
        let r_px = radius * s;

        let cx1 = (thumb.x + thumb.w * 0.5) * s;
        let cy1 = (thumb.y + thumb.h * 0.5) * s;
        let hw1 = thumb.w * 0.5 * s;
        let hh1 = thumb.h * 0.5 * s;

        let cx2 = (sec.x + sec.w * 0.5) * s;
        let cy2 = (sec.y + sec.h * 0.5) * s;
        let hw2 = sec.w * 0.5 * s;
        let hh2 = sec.h * 0.5 * s;

        let r1 = r_px.min(hw1).min(hh1);
        let r2 = r_px.min(hw2).min(hh2);

        let effective = if state.quality == GlassQuality::Off || state.high_contrast {
            GlassMaterial::Chrome
        } else {
            material
        };
        let params = effective.params();
        let is_clear = matches!(effective, GlassMaterial::Clear);
        let bevel_px = (params.bevel * s).max(2.0);
        let refract_px = if state.quality == GlassQuality::Full {
            params.refract_px * s * (1.0 + 0.6 * state.press)
        } else {
            0.0
        };

        let min_x = ((min_rx * s).floor() as i32 - 1).max(0);
        let max_x = ((max_rx * s).ceil() as i32 + 1).min(self.width as i32 - 1);
        let min_y = ((min_ry * s).floor() as i32 - 1).max(0);
        let max_y = ((max_ry * s).ceil() as i32 + 1).min(self.height as i32 - 1);
        let inv_div = blur_sample
            .map(|b| 1.0 / b.scale_div.max(1.0))
            .unwrap_or(1.0);

        for py in min_y..=max_y {
            let fy = py as f32 + 0.5;
            for px in min_x..=max_x {
                let fx = px as f32 + 0.5;
                let (d1, nx1, ny1) = rounded_rect_sdf_grad(fx, fy, cx1, cy1, hw1, hh1, r1);
                let (d2, nx2, ny2) = rounded_rect_sdf_grad(fx, fy, cx2, cy2, hw2, hh2, r2);
                let (d, w1) = if k_px <= 0.001 {
                    if d1 <= d2 {
                        (d1, 1.0)
                    } else {
                        (d2, 0.0)
                    }
                } else {
                    let h = (0.5 + 0.5 * (d2 - d1) / k_px).clamp(0.0, 1.0);
                    let mix_val = d2 + (d1 - d2) * h - k_px * h * (1.0 - h);
                    (mix_val, h)
                };
                let cov = (0.5 - d / 1.5).clamp(0.0, 1.0);
                if cov <= 0.004 {
                    continue;
                }
                let gx = nx1 * w1 + nx2 * (1.0 - w1);
                let gy = ny1 * w1 + ny2 * (1.0 - w1);
                let glen = (gx * gx + gy * gy).sqrt();
                let (nx, ny) = if glen > 0.0001 {
                    (gx / glen, gy / glen)
                } else {
                    (0.0, -1.0)
                };
                let slope = if refract_px > 0.0 && -d < bevel_px + 2.0 {
                    bevel_slope(d, bevel_px, 2.0)
                } else {
                    0.0
                };
                let mut col = if let Some(blur) = blur_sample {
                    blur.sample_bilinear(
                        (fx - nx * slope * refract_px) * inv_div,
                        (fy - ny * slope * refract_px) * inv_div,
                    )
                } else {
                    [0.14, 0.17, 0.22]
                };
                col = shade_glass_rgb(col, &params, is_clear);
                let spec = if -d < bevel_px + 2.0 {
                    dual_lobe_specular(
                        d,
                        nx,
                        ny,
                        GLOBAL_LIGHT_X,
                        GLOBAL_LIGHT_Y,
                        bevel_px,
                        params.rim_band_max * s,
                        params.spec_strength,
                        state.press,
                        cov,
                    )
                } else {
                    0.0
                };
                self.blend_at(
                    px,
                    py,
                    ColorRgba::rgba(
                        (col[0] + spec).clamp(0.0, 1.0),
                        (col[1] + spec).clamp(0.0, 1.0),
                        (col[2] + spec).clamp(0.0, 1.0),
                        cov,
                    ),
                );
            }
        }
    }

    /// Blurs only `rect + pad` from `self.pixels` in place and applies Clear/Prominent glass.
    /// Intended for HUD/Toolbar floating directly over live mirrored video frames.
    pub fn draw_live_glass_rect(
        &mut self,
        rect: Rect,
        radius: f32,
        material: GlassMaterial,
        state: GlassState,
    ) -> bool {
        if state.quality == GlassQuality::Off || state.high_contrast {
            return self.draw_liquid_glass(rect, radius, material, state, None);
        }
        let s = self.scale;
        let pad_px = (12.0 * s).ceil() as usize;
        let rx0 = ((rect.x * s).floor() as isize - pad_px as isize).max(0) as usize;
        let ry0 = ((rect.y * s).floor() as isize - pad_px as isize).max(0) as usize;
        let rx1 = ((rect.x + rect.w) * s + pad_px as f32)
            .ceil()
            .min(self.width as f32) as usize;
        let ry1 = ((rect.y + rect.h) * s + pad_px as f32)
            .ceil()
            .min(self.height as f32) as usize;
        if rx1 <= rx0 || ry1 <= ry0 {
            return false;
        }
        let blur_rad = (material.params().blur_radius * s).round() as usize;
        let local_blur = BlurBuffer::from_region_blur(
            &self.pixels,
            self.width,
            self.height,
            (rx0, ry0, rx1 - rx0, ry1 - ry0),
            2,
            blur_rad,
        );
        let shifted = BlurOffsetSample {
            origin_x: rx0 as f32,
            origin_y: ry0 as f32,
            blur: &local_blur,
        };
        self.draw_liquid_glass_impl(rect, radius, material, state, Some(&shifted))
    }

    pub fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, color: ColorRgba) {
        let s = self.scale;
        let pcx = cx * s;
        let pcy = cy * s;
        let pr = radius * s;
        let min_x = ((pcx - pr).floor() as i32 - 1).max(0);
        let max_x = ((pcx + pr).ceil() as i32 + 1).min(self.width as i32 - 1);
        let min_y = ((pcy - pr).floor() as i32 - 1).max(0);
        let max_y = ((pcy + pr).ceil() as i32 + 1).min(self.height as i32 - 1);

        for py in min_y..=max_y {
            let dy = (py as f32 + 0.5) - pcy;
            for px in min_x..=max_x {
                let dx = (px as f32 + 0.5) - pcx;
                let dist = (dx * dx + dy * dy).sqrt() - pr;
                if dist < 0.75 {
                    let aa = (0.75 - dist).clamp(0.0, 1.0);
                    self.blend_at(px, py, color.with_alpha(aa));
                }
            }
        }
    }

    pub fn stroke_circle(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        stroke_w: f32,
        color: ColorRgba,
    ) {
        let s = self.scale;
        let pcx = cx * s;
        let pcy = cy * s;
        let pr = radius * s;
        let half_sw = (stroke_w * s).max(1.0) * 0.5;
        let outer = pr + half_sw;
        let min_x = ((pcx - outer).floor() as i32 - 1).max(0);
        let max_x = ((pcx + outer).ceil() as i32 + 1).min(self.width as i32 - 1);
        let min_y = ((pcy - outer).floor() as i32 - 1).max(0);
        let max_y = ((pcy + outer).ceil() as i32 + 1).min(self.height as i32 - 1);

        for py in min_y..=max_y {
            let dy = (py as f32 + 0.5) - pcy;
            for px in min_x..=max_x {
                let dx = (px as f32 + 0.5) - pcx;
                let edge_dist = ((dx * dx + dy * dy).sqrt() - pr).abs() - half_sw;
                if edge_dist < 0.75 {
                    let aa = (0.75 - edge_dist).clamp(0.0, 1.0);
                    self.blend_at(px, py, color.with_alpha(aa));
                }
            }
        }
    }

    pub fn draw_radial_glow(
        &mut self,
        cx: f32,
        cy: f32,
        inner_r: f32,
        outer_r: f32,
        color: ColorRgba,
    ) {
        let s = self.scale;
        let pcx = cx * s;
        let pcy = cy * s;
        let pir = inner_r * s;
        let por = (outer_r * s).max(pir + 1.0);
        let min_x = ((pcx - por).floor() as i32).max(0);
        let max_x = ((pcx + por).ceil() as i32).min(self.width as i32 - 1);
        let min_y = ((pcy - por).floor() as i32).max(0);
        let max_y = ((pcy + por).ceil() as i32).min(self.height as i32 - 1);

        for py in min_y..=max_y {
            let dy = (py as f32 + 0.5) - pcy;
            for px in min_x..=max_x {
                let dx = (px as f32 + 0.5) - pcx;
                let d = (dx * dx + dy * dy).sqrt();
                if d < por {
                    let t = (1.0 - ((d - pir).max(0.0) / (por - pir))).clamp(0.0, 1.0);
                    self.blend_at(px, py, color.with_alpha(t * t));
                }
            }
        }
    }

    pub fn draw_line_aa(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        stroke_w: f32,
        color: ColorRgba,
    ) {
        let s = self.scale;
        let ax = x0 * s;
        let ay = y0 * s;
        let bx = x1 * s;
        let by = y1 * s;
        let half_sw = (stroke_w * s).max(1.0) * 0.5;
        let vx = bx - ax;
        let vy = by - ay;
        let len2 = (vx * vx + vy * vy).max(1e-6);

        let min_x = (ax.min(bx) - half_sw - 1.5).floor() as i32;
        let max_x = (ax.max(bx) + half_sw + 1.5).ceil() as i32;
        let min_y = (ay.min(by) - half_sw - 1.5).floor() as i32;
        let max_y = (ay.max(by) + half_sw + 1.5).ceil() as i32;

        for py in min_y.max(0)..=max_y.min(self.height as i32 - 1) {
            let fy = py as f32 + 0.5;
            for px in min_x.max(0)..=max_x.min(self.width as i32 - 1) {
                let fx = px as f32 + 0.5;
                let t = (((fx - ax) * vx + (fy - ay) * vy) / len2).clamp(0.0, 1.0);
                let dx = fx - (ax + t * vx);
                let dy = fy - (ay + t * vy);
                let d = (dx * dx + dy * dy).sqrt() - half_sw;
                if d < 0.75 {
                    let aa = (0.75 - d).clamp(0.0, 1.0);
                    self.blend_at(px, py, color.with_alpha(aa));
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_kind(
        &mut self,
        fonts: &mut FontRenderer,
        text: &str,
        x: f32,
        y: f32,
        logical_px: f32,
        kind: FontFaceKind,
        color: ColorRgba,
    ) {
        let s = self.scale;
        let px_size = logical_px * s;
        let mut cursor_x = x * s;
        let baseline_y = (y + logical_px * 0.90) * s;

        for ch in text.chars() {
            let Some(glyph) = fonts.get_glyph(ch, px_size, kind) else {
                cursor_x += px_size * 0.56;
                continue;
            };
            let gx = cursor_x.round() as i32 + glyph.offset_x;
            let gy = baseline_y.round() as i32 + glyph.offset_y;
            for row in 0..glyph.height {
                let py = gy + row as i32;
                if py < 0 || py >= self.height as i32 {
                    continue;
                }
                for col in 0..glyph.width {
                    let cov = glyph.bitmap[row * glyph.width + col];
                    if cov == 0 {
                        continue;
                    }
                    let px = gx + col as i32;
                    if px < 0 || px >= self.width as i32 {
                        continue;
                    }
                    let c = color.with_alpha(cov as f32 / 255.0);
                    let idx = (py as usize) * self.width + (px as usize);
                    self.pixels[idx] = ColorRgba::blend_argb(self.pixels[idx], c);
                }
            }
            cursor_x += glyph.advance_px;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_text(
        &mut self,
        fonts: &mut FontRenderer,
        text: &str,
        x: f32,
        y: f32,
        logical_px: f32,
        bold: bool,
        color: ColorRgba,
    ) {
        self.draw_text_kind(
            fonts,
            text,
            x,
            y,
            logical_px,
            if bold {
                FontFaceKind::Bold
            } else {
                FontFaceKind::Regular
            },
            color,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_shadowed(
        &mut self,
        fonts: &mut FontRenderer,
        text: &str,
        x: f32,
        y: f32,
        logical_px: f32,
        kind: FontFaceKind,
        color: ColorRgba,
        shadow: bool,
    ) {
        if shadow {
            self.draw_text_kind(
                fonts,
                text,
                x,
                y + 0.5,
                logical_px,
                kind,
                palette::CONTACT_SHADOW.with_alpha(0.35),
            );
        }
        self.draw_text_kind(fonts, text, x, y, logical_px, kind, color);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_centered(
        &mut self,
        fonts: &mut FontRenderer,
        text: &str,
        cx: f32,
        y: f32,
        logical_px: f32,
        bold: bool,
        color: ColorRgba,
    ) {
        let w = fonts.measure_text(text, logical_px, bold);
        self.draw_text(fonts, text, cx - w * 0.5, y, logical_px, bold, color);
    }

    // ---- Shared Vector Glyphs -----------------------------------------------

    pub fn draw_icon_iphone(&mut self, cx: f32, cy: f32, h: f32, stroke: f32, color: ColorRgba) {
        let w = h * 0.52;
        let r = w * 0.22;
        let rect = Rect::new(cx - w * 0.5, cy - h * 0.5, w, h);
        self.stroke_rounded_rect(rect, r, stroke, color);
        let island_w = w * 0.34;
        let island_h = (h * 0.06).max(2.0);
        self.fill_rounded_rect(
            Rect::new(cx - island_w * 0.5, rect.y + h * 0.09, island_w, island_h),
            island_h * 0.5,
            color,
        );
        let bar_w = w * 0.36;
        self.draw_line_aa(
            cx - bar_w * 0.5,
            rect.y + h * 0.89,
            cx + bar_w * 0.5,
            rect.y + h * 0.89,
            (stroke * 0.85).max(1.0),
            color.with_alpha(0.8),
        );
    }

    pub fn draw_icon_refresh(&mut self, cx: f32, cy: f32, r: f32, color: ColorRgba) {
        let steps = 20;
        let start = -0.3_f32;
        let end = 4.6_f32;
        for i in 0..steps {
            let t0 = start + (end - start) * (i as f32 / steps as f32);
            let t1 = start + (end - start) * ((i + 1) as f32 / steps as f32);
            self.draw_line_aa(
                cx + r * t0.cos(),
                cy + r * t0.sin(),
                cx + r * t1.cos(),
                cy + r * t1.sin(),
                1.5,
                color,
            );
        }
        let tip_x = cx + r * start.cos();
        let tip_y = cy + r * start.sin();
        self.draw_line_aa(tip_x, tip_y, tip_x - 3.2, tip_y - 0.8, 1.5, color);
        self.draw_line_aa(tip_x, tip_y, tip_x + 0.8, tip_y - 3.2, 1.5, color);
    }

    pub fn draw_icon_gear(&mut self, cx: f32, cy: f32, r: f32, color: ColorRgba) {
        self.stroke_circle(cx, cy, r * 0.58, 1.5, color);
        self.stroke_circle(cx, cy, r * 0.24, 1.3, color);
        for i in 0..8 {
            let a = (i as f32) * std::f32::consts::FRAC_PI_4;
            self.draw_line_aa(
                cx + r * 0.68 * a.cos(),
                cy + r * 0.68 * a.sin(),
                cx + r * 0.96 * a.cos(),
                cy + r * 0.96 * a.sin(),
                1.8,
                color,
            );
        }
    }

    pub fn draw_icon_sparkles(&mut self, cx: f32, cy: f32, r: f32, color: ColorRgba) {
        self.draw_line_aa(cx, cy - r, cx, cy + r, 1.4, color);
        self.draw_line_aa(cx - r, cy, cx + r, cy, 1.4, color);
        let d = r * 0.45;
        self.draw_line_aa(cx - d, cy - d, cx + d, cy + d, 1.1, color.with_alpha(0.75));
        self.draw_line_aa(cx - d, cy + d, cx + d, cy - d, 1.1, color.with_alpha(0.75));
    }

    pub fn draw_icon_usb(&mut self, cx: f32, cy: f32, r: f32, color: ColorRgba) {
        self.draw_line_aa(cx - r, cy, cx + r * 0.65, cy, 1.5, color);
        self.fill_circle(cx - r * 0.9, cy, 1.6, color);
        self.draw_line_aa(cx + r * 0.5, cy - 2.6, cx + r, cy, 1.5, color);
        self.draw_line_aa(cx + r * 0.5, cy + 2.6, cx + r, cy, 1.5, color);
        self.draw_line_aa(cx - r * 0.3, cy, cx + r * 0.15, cy - r * 0.58, 1.2, color);
        self.fill_circle(cx + r * 0.22, cy - r * 0.58, 1.2, color);
    }

    pub fn draw_icon_wifi(&mut self, cx: f32, cy: f32, r: f32, color: ColorRgba) {
        self.fill_circle(cx, cy + r * 0.55, (r * 0.15).max(1.2), color);
        for (rad, alpha) in [(r * 0.48, 0.95), (r * 0.88, 0.85)] {
            let steps = 10;
            let a0 = -2.35_f32;
            let a1 = -0.79_f32;
            for i in 0..steps {
                let t0 = a0 + (a1 - a0) * (i as f32 / steps as f32);
                let t1 = a0 + (a1 - a0) * ((i + 1) as f32 / steps as f32);
                self.draw_line_aa(
                    cx + rad * t0.cos(),
                    cy + r * 0.5 + rad * t0.sin(),
                    cx + rad * t1.cos(),
                    cy + r * 0.5 + rad * t1.sin(),
                    1.4,
                    color.with_alpha(alpha),
                );
            }
        }
    }

    pub fn draw_icon_airplay(
        &mut self,
        cx: f32,
        cy: f32,
        size: f32,
        stroke: f32,
        color: ColorRgba,
    ) {
        let w = size;
        let h = size * 0.72;
        let rect = Rect::new(cx - w * 0.5, cy - h * 0.56, w, h);
        self.stroke_rounded_rect(rect, size * 0.12, stroke, color);
        let tri_h = size * 0.26;
        let tri_w = size * 0.32;
        let base_y = rect.y + rect.h + tri_h * 0.48;
        let apex_y = rect.y + rect.h - tri_h * 0.45;
        self.draw_line_aa(cx, apex_y, cx - tri_w * 0.5, base_y, stroke, color);
        self.draw_line_aa(cx, apex_y, cx + tri_w * 0.5, base_y, stroke, color);
        self.draw_line_aa(
            cx - tri_w * 0.5,
            base_y,
            cx + tri_w * 0.5,
            base_y,
            stroke,
            color,
        );
    }

    pub fn draw_icon_play(&mut self, cx: f32, cy: f32, r: f32, color: ColorRgba) {
        let s = self.scale;
        let x0 = (cx - r * 0.45) * s;
        let x1 = (cx + r * 0.7) * s;
        let y0 = (cy - r * 0.65) * s;
        let y1 = (cy + r * 0.65) * s;
        let yc = cy * s;
        for py in (y0.floor() as i32)..=(y1.ceil() as i32) {
            let fy = py as f32 + 0.5;
            for px in (x0.floor() as i32)..=(x1.ceil() as i32) {
                let fx = px as f32 + 0.5;
                if fx >= x0 && fx <= x1 {
                    let t = ((fx - x0) / (x1 - x0).max(1.0)).clamp(0.0, 1.0);
                    if (fy - yc).abs() <= (yc - y0) * (1.0 - t) {
                        self.blend_at(px, py, color);
                    }
                }
            }
        }
    }

    pub fn draw_icon_stop(&mut self, cx: f32, cy: f32, r: f32, color: ColorRgba) {
        self.fill_rounded_rect(
            Rect::new(cx - r * 0.55, cy - r * 0.55, r * 1.1, r * 1.1),
            2.0,
            color,
        );
    }

    pub fn draw_icon_close(&mut self, cx: f32, cy: f32, r: f32, color: ColorRgba) {
        self.draw_line_aa(cx - r, cy - r, cx + r, cy + r, 1.5, color);
        self.draw_line_aa(cx - r, cy + r, cx + r, cy - r, 1.5, color);
    }

    pub fn draw_icon_check(&mut self, cx: f32, cy: f32, r: f32, color: ColorRgba) {
        self.draw_line_aa(
            cx - r * 0.65,
            cy + r * 0.05,
            cx - r * 0.1,
            cy + r * 0.55,
            1.8,
            color,
        );
        self.draw_line_aa(
            cx - r * 0.1,
            cy + r * 0.55,
            cx + r * 0.7,
            cy - r * 0.45,
            1.8,
            color,
        );
    }

    pub fn draw_icon_bell(&mut self, cx: f32, cy: f32, r: f32, color: ColorRgba) {
        self.fill_circle(cx, cy - r * 0.10, r * 0.55, color);
        self.draw_line_aa(
            cx - r * 0.72,
            cy + r * 0.48,
            cx + r * 0.72,
            cy + r * 0.48,
            1.5,
            color,
        );
        self.fill_circle(cx, cy + r * 0.72, r * 0.22, color);
    }

    // ---- Mirror Toolbar Glyphs (`16px` line style) ---------------------------

    pub fn draw_icon_home(&mut self, cx: f32, cy: f32, r: f32, color: ColorRgba) {
        self.draw_line_aa(cx - r * 0.85, cy - r * 0.05, cx, cy - r * 0.82, 1.5, color);
        self.draw_line_aa(cx, cy - r * 0.82, cx + r * 0.85, cy - r * 0.05, 1.5, color);
        self.draw_line_aa(
            cx - r * 0.6,
            cy + r * 0.08,
            cx - r * 0.6,
            cy + r * 0.75,
            1.5,
            color,
        );
        self.draw_line_aa(
            cx + r * 0.6,
            cy + r * 0.08,
            cx + r * 0.6,
            cy + r * 0.75,
            1.5,
            color,
        );
        self.draw_line_aa(
            cx - r * 0.6,
            cy + r * 0.75,
            cx + r * 0.6,
            cy + r * 0.75,
            1.5,
            color,
        );
    }

    pub fn draw_icon_back(&mut self, cx: f32, cy: f32, r: f32, color: ColorRgba) {
        self.draw_line_aa(cx + r * 0.35, cy - r * 0.7, cx - r * 0.35, cy, 1.7, color);
        self.draw_line_aa(cx - r * 0.35, cy, cx + r * 0.35, cy + r * 0.7, 1.7, color);
    }

    pub fn draw_icon_lock(&mut self, cx: f32, cy: f32, r: f32, color: ColorRgba) {
        let body = Rect::new(cx - r * 0.65, cy - r * 0.12, r * 1.3, r * 0.92);
        self.stroke_rounded_rect(body, 2.2, 1.4, color);
        self.draw_line_aa(
            cx - r * 0.36,
            cy - r * 0.12,
            cx - r * 0.36,
            cy - r * 0.56,
            1.4,
            color,
        );
        self.draw_line_aa(
            cx + r * 0.36,
            cy - r * 0.12,
            cx + r * 0.36,
            cy - r * 0.56,
            1.4,
            color,
        );
        self.draw_line_aa(
            cx - r * 0.36,
            cy - r * 0.56,
            cx + r * 0.36,
            cy - r * 0.56,
            1.4,
            color,
        );
    }

    pub fn draw_icon_volume(&mut self, cx: f32, cy: f32, r: f32, up: bool, color: ColorRgba) {
        self.draw_line_aa(cx - r * 0.65, cy, cx + r * 0.05, cy, 1.6, color);
        if up {
            self.draw_line_aa(
                cx - r * 0.30,
                cy - r * 0.35,
                cx - r * 0.30,
                cy + r * 0.35,
                1.6,
                color,
            );
        }
        self.draw_line_aa(
            cx + r * 0.35,
            cy - r * 0.4,
            cx + r * 0.65,
            cy - r * 0.15,
            1.3,
            color,
        );
        self.draw_line_aa(
            cx + r * 0.65,
            cy - r * 0.15,
            cx + r * 0.65,
            cy + r * 0.15,
            1.3,
            color,
        );
        self.draw_line_aa(
            cx + r * 0.65,
            cy + r * 0.15,
            cx + r * 0.35,
            cy + r * 0.4,
            1.3,
            color,
        );
    }

    pub fn draw_icon_camera(&mut self, cx: f32, cy: f32, r: f32, color: ColorRgba) {
        let body = Rect::new(cx - r * 0.85, cy - r * 0.5, r * 1.7, r * 1.15);
        self.stroke_rounded_rect(body, 2.5, 1.4, color);
        self.stroke_circle(cx, cy + r * 0.08, r * 0.32, 1.3, color);
        self.draw_line_aa(
            cx - r * 0.35,
            cy - r * 0.65,
            cx + r * 0.35,
            cy - r * 0.65,
            1.4,
            color,
        );
    }

    pub fn draw_icon_rotate(&mut self, cx: f32, cy: f32, r: f32, color: ColorRgba) {
        self.draw_icon_refresh(cx, cy, r * 0.85, color);
    }

    pub fn draw_icon_mute(&mut self, cx: f32, cy: f32, r: f32, muted: bool, color: ColorRgba) {
        self.draw_line_aa(
            cx - r * 0.72,
            cy - r * 0.25,
            cx - r * 0.4,
            cy - r * 0.25,
            1.5,
            color,
        );
        self.draw_line_aa(cx - r * 0.4, cy - r * 0.25, cx, cy - r * 0.62, 1.5, color);
        self.draw_line_aa(cx, cy - r * 0.62, cx, cy + r * 0.62, 1.5, color);
        self.draw_line_aa(cx, cy + r * 0.62, cx - r * 0.4, cy + r * 0.25, 1.5, color);
        self.draw_line_aa(
            cx - r * 0.4,
            cy + r * 0.25,
            cx - r * 0.72,
            cy + r * 0.25,
            1.5,
            color,
        );
        self.draw_line_aa(
            cx - r * 0.72,
            cy - r * 0.25,
            cx - r * 0.72,
            cy + r * 0.25,
            1.5,
            color,
        );
        if muted {
            self.draw_line_aa(
                cx + r * 0.25,
                cy - r * 0.35,
                cx + r * 0.75,
                cy + r * 0.35,
                1.5,
                color,
            );
            self.draw_line_aa(
                cx + r * 0.25,
                cy + r * 0.35,
                cx + r * 0.75,
                cy - r * 0.35,
                1.5,
                color,
            );
        } else {
            self.draw_line_aa(cx + r * 0.36, cy - r * 0.36, cx + r * 0.62, cy, 1.3, color);
            self.draw_line_aa(cx + r * 0.62, cy, cx + r * 0.36, cy + r * 0.36, 1.3, color);
        }
    }

    pub fn draw_icon_pin(&mut self, cx: f32, cy: f32, r: f32, color: ColorRgba) {
        self.draw_line_aa(
            cx - r * 0.55,
            cy - r * 0.72,
            cx + r * 0.55,
            cy - r * 0.72,
            1.5,
            color,
        );
        self.draw_line_aa(
            cx - r * 0.38,
            cy - r * 0.72,
            cx - r * 0.55,
            cy + r * 0.12,
            1.5,
            color,
        );
        self.draw_line_aa(
            cx + r * 0.38,
            cy - r * 0.72,
            cx + r * 0.55,
            cy + r * 0.12,
            1.5,
            color,
        );
        self.draw_line_aa(
            cx - r * 0.62,
            cy + r * 0.12,
            cx + r * 0.62,
            cy + r * 0.12,
            1.5,
            color,
        );
        self.draw_line_aa(cx, cy + r * 0.12, cx, cy + r * 0.85, 1.5, color);
    }

    pub fn draw_icon_fullscreen(&mut self, cx: f32, cy: f32, r: f32, color: ColorRgba) {
        self.draw_line_aa(
            cx - r * 0.75,
            cy - r * 0.75,
            cx - r * 0.25,
            cy - r * 0.75,
            1.5,
            color,
        );
        self.draw_line_aa(
            cx - r * 0.75,
            cy - r * 0.75,
            cx - r * 0.75,
            cy - r * 0.25,
            1.5,
            color,
        );
        self.draw_line_aa(
            cx + r * 0.75,
            cy - r * 0.75,
            cx + r * 0.25,
            cy - r * 0.75,
            1.5,
            color,
        );
        self.draw_line_aa(
            cx + r * 0.75,
            cy - r * 0.75,
            cx + r * 0.75,
            cy - r * 0.25,
            1.5,
            color,
        );
        self.draw_line_aa(
            cx - r * 0.75,
            cy + r * 0.75,
            cx - r * 0.25,
            cy + r * 0.75,
            1.5,
            color,
        );
        self.draw_line_aa(
            cx - r * 0.75,
            cy + r * 0.75,
            cx - r * 0.75,
            cy + r * 0.25,
            1.5,
            color,
        );
        self.draw_line_aa(
            cx + r * 0.75,
            cy + r * 0.75,
            cx + r * 0.25,
            cy + r * 0.75,
            1.5,
            color,
        );
        self.draw_line_aa(
            cx + r * 0.75,
            cy + r * 0.75,
            cx + r * 0.75,
            cy + r * 0.25,
            1.5,
            color,
        );
    }
}

struct BlurOffsetSample<'a> {
    origin_x: f32,
    origin_y: f32,
    blur: &'a BlurBuffer,
}

impl<'a> BlurOffsetSample<'a> {
    #[inline]
    fn sample(&self, fx: f32, fy: f32) -> [f32; 3] {
        let inv = 1.0 / self.blur.scale_div.max(1.0);
        self.blur
            .sample_bilinear((fx - self.origin_x) * inv, (fy - self.origin_y) * inv)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bevel_slope_is_rim_concentrated_and_bounded() {
        let at_edge = bevel_slope(0.0, 20.0, 2.0);
        let mid = bevel_slope(-10.0, 20.0, 2.0);
        let flat = bevel_slope(-20.0, 20.0, 2.0);
        assert!((at_edge - 1.0).abs() < 1e-4);
        assert!(mid > 0.0 && mid < 0.25);
        assert!(flat.abs() < 1e-4);
    }

    #[test]
    fn adaptive_tint_brightens_dark_and_darkens_bright() {
        let (dark_out, dark_lum) = adaptive_tint_pixel([0.08, 0.09, 0.12]);
        assert!(dark_lum < 0.2);
        assert!(dark_out[0] > 0.08 && dark_out[2] > 0.12);

        let (bright_out, bright_lum) = adaptive_tint_pixel([0.92, 0.94, 0.95]);
        assert!(bright_lum > 0.85);
        assert!(bright_out[0] < 0.92 && bright_out[1] < 0.94);
    }

    #[test]
    fn dual_lobe_specular_peaks_along_light_axis_and_vanishes_perpendicular() {
        let lit = dual_lobe_specular(
            -1.0,
            -GLOBAL_LIGHT_X,
            -GLOBAL_LIGHT_Y,
            GLOBAL_LIGHT_X,
            GLOBAL_LIGHT_Y,
            20.0,
            6.0,
            1.0,
            0.0,
            1.0,
        );
        let opp = dual_lobe_specular(
            -1.0,
            GLOBAL_LIGHT_X,
            GLOBAL_LIGHT_Y,
            GLOBAL_LIGHT_X,
            GLOBAL_LIGHT_Y,
            20.0,
            6.0,
            1.0,
            0.0,
            1.0,
        );
        let perp = dual_lobe_specular(
            -1.0,
            -GLOBAL_LIGHT_Y,
            GLOBAL_LIGHT_X,
            GLOBAL_LIGHT_X,
            GLOBAL_LIGHT_Y,
            20.0,
            6.0,
            1.0,
            0.0,
            1.0,
        );
        assert!(lit > 0.65);
        assert!(opp > 0.65);
        assert!(perp < 1e-4);
        assert!(lit >= opp);
    }

    #[test]
    fn smin_poly_bridges_overlapping_shapes_smoothly() {
        let hard = 12.0_f32.min(12.0);
        let merged = smin_poly(12.0, 12.0, 10.0);
        assert!(merged < hard);
        assert!((merged - (12.0 - 2.5)).abs() < 1e-4);
    }

    #[test]
    fn prominent_tint_preserves_brightness_variation() {
        let dim = prominent_tint_pixel([0.1, 0.1, 0.1], palette::TIDE_BLUE.with_alpha(0.55));
        let bright = prominent_tint_pixel([0.8, 0.8, 0.8], palette::TIDE_BLUE.with_alpha(0.55));
        assert!(bright[2] > dim[2]);
    }

    #[test]
    fn rounded_rect_sdf_grad_matches_numerical_gradient() {
        let (cx, cy, hw, hh, r) = (200.0, 150.0, 120.0, 80.0, 22.0);
        for &(px, py) in &[
            (200.0, 72.0),  // top edge bevel
            (318.0, 150.0), // right edge bevel
            (84.0, 74.0),   // top-left corner arc
            (312.0, 224.0), // bottom-right corner arc
        ] {
            let (d, nx, ny) = rounded_rect_sdf_grad(px, py, cx, cy, hw, hh, r);
            let d_num = rounded_rect_sdf(px, py, cx, cy, hw, hh, r);
            assert!((d - d_num).abs() < 1e-3, "d mismatch at ({px}, {py})");
            let gx = rounded_rect_sdf(px + 0.5, py, cx, cy, hw, hh, r)
                - rounded_rect_sdf(px - 0.5, py, cx, cy, hw, hh, r);
            let gy = rounded_rect_sdf(px, py + 0.5, cx, cy, hw, hh, r)
                - rounded_rect_sdf(px, py - 0.5, cx, cy, hw, hh, r);
            let len = (gx * gx + gy * gy).sqrt();
            assert!((nx - gx / len).abs() < 0.05 && (ny - gy / len).abs() < 0.05);
        }
    }

    #[test]
    fn optimized_glass_paths_render_valid_pixels() {
        let mut cache = BackdropCache::new();
        cache.ensure(1920, 1080, 1.0);
        let mut canvas = Canvas::new(1920, 1080, 1.0);
        canvas.from_backdrop(&cache);
        let stage = Rect::new(314.0, 14.0, 1592.0, 1052.0);
        let start = std::time::Instant::now();
        canvas.draw_liquid_glass(
            stage,
            22.0,
            GlassMaterial::Regular,
            GlassState::with_shadow(GlassQuality::Full, false),
            Some(&cache.blur),
        );
        let static_ms = start.elapsed().as_secs_f32() * 1000.0;

        let dyn_start = std::time::Instant::now();
        canvas.draw_liquid_merge_thumb(
            Rect::new(20.0, 68.0, 58.0, 38.0),
            Some(Rect::new(144.0, 68.0, 58.0, 38.0)),
            12.0,
            10.0,
            GlassMaterial::Regular,
            GlassState::nested(GlassQuality::Full, true, 0.3),
            Some(&cache.blur),
        );
        canvas.draw_liquid_glass(
            Rect::new(980.0, 520.0, 200.0, 44.0),
            22.0,
            GlassMaterial::Prominent(palette::TIDE_BLUE),
            GlassState::with_shadow(GlassQuality::Full, true),
            Some(&cache.blur),
        );
        let dyn_ms = dyn_start.elapsed().as_secs_f32() * 1000.0;
        eprintln!("Bench 1080p Full: static_stage={static_ms:.2}ms, dynamic_widgets={dyn_ms:.2}ms");

        let center_px = canvas.pixels[540 * 1920 + 1100];
        assert_ne!(center_px, 0);
        assert_ne!(center_px, cache.raw[540 * 1920 + 1100]);

        // Regression test: empty backing buffer reused with matching width/height must still allocate.
        let mut reused = Canvas::from_backing(Vec::new(), cache.width, cache.height, 1.0);
        reused.from_backdrop(&cache);
        reused.draw_liquid_glass(
            stage,
            22.0,
            GlassMaterial::Regular,
            GlassState::with_shadow(GlassQuality::Full, false),
            Some(&cache.blur),
        );
        assert_eq!(reused.pixels.len(), 1920 * 1080);
    }
}
