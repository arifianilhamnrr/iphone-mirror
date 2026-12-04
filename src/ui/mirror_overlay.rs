// language: Rust, file: src/ui/mirror_overlay.rs
//! Shared Mirror Window Toolbar & HUD (Clear / Prominent Liquid Glass).
//!
//! Renders identically into:
//! - Linux XRGB framebuffers via live sub-rect blur (`composite_over_xrgb`)
//! - macOS Metal transparent BGRA overlay textures (`render_transparent_overlay`)
//!
//! Computes shared hit-regions so toolbar clicks never pass through to the phone.

use crate::{
    input::coordinate_mapper::DisplayRotation,
    ui::glass::{
        palette, Canvas, ColorRgba, FontFaceKind, FontRenderer, GlassMaterial, GlassQuality,
        GlassState, Rect,
    },
};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolbarAction {
    Home,
    Back,
    Lock,
    VolumeDown,
    VolumeUp,
    Screenshot,
    Rotate,
    MuteAudio,
    AlwaysOnTop,
    Fullscreen,
}

impl ToolbarAction {
    pub fn tooltip(self) -> (&'static str, &'static str) {
        match self {
            Self::Home => ("Home", "Ctrl+H"),
            Self::Back => ("Back", "Esc"),
            Self::Lock => ("Lock", "Ctrl+L"),
            Self::VolumeDown => ("Volume Down", "Ctrl+["),
            Self::VolumeUp => ("Volume Up", "Ctrl+]"),
            Self::Screenshot => ("Screenshot", "Ctrl+S"),
            Self::Rotate => ("Rotate", "Ctrl+R"),
            Self::MuteAudio => ("Mute Audio", "Ctrl+M"),
            Self::AlwaysOnTop => ("Always on Top", "Ctrl+T"),
            Self::Fullscreen => ("Fullscreen", "Ctrl+Cmd+F"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HudDotKind {
    Live,
    WarningPulse,
    Error,
    Info,
}

#[derive(Debug, Clone)]
pub struct HudBanner {
    pub dot: HudDotKind,
    pub label: String,
    pub detail: Option<String>,
    pub persistent: bool,
    pub set_at: Instant,
}

#[derive(Debug, Clone)]
pub struct TransferHudState {
    pub label: String,
    pub percent: Option<f32>,
    pub is_error: bool,
    pub expires_at: Option<Instant>,
}

#[derive(Debug, Clone)]
pub struct DropHoverState {
    pub file_count: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct MirrorOverlayInput {
    pub audio_muted: bool,
    pub always_on_top: bool,
    pub fullscreen: bool,
    pub landscape: bool,
    pub rotation: DisplayRotation,
    pub frame_count: u64,
    pub frame_size: Option<(usize, usize)>,
}

#[derive(Debug, Clone)]
struct ToolbarButtonRect {
    rect: Rect,
    action: ToolbarAction,
}

pub struct MirrorOverlay {
    fonts: FontRenderer,
    pub show_toolbar: bool,
    pub show_diagnostics: bool,
    pub glass_quality: GlassQuality,
    last_pointer_activity: Instant,
    cursor_logical: Option<(f32, f32)>,
    hovered_button: Option<ToolbarAction>,
    hover_started: Option<Instant>,
    pressed_button: Option<(ToolbarAction, Instant)>,
    toolbar_bounds: Rect,
    button_rects: Vec<ToolbarButtonRect>,
    toolbar_opacity: f32,
    last_tick: Instant,
    last_fps_sample: Instant,
    last_frame_count: u64,
    measured_fps: f32,
    hud_banner: Option<HudBanner>,
    transfer_hud: Option<TransferHudState>,
    drop_hover: Option<DropHoverState>,
    hud_bright_bg: bool,
    toolbar_bright_bg: bool,
    scratch_pixels: Vec<u32>,
}

impl MirrorOverlay {
    pub fn new(show_toolbar: bool, glass_quality: GlassQuality) -> Self {
        let now = Instant::now();
        Self {
            fonts: FontRenderer::new(),
            show_toolbar,
            show_diagnostics: false,
            glass_quality,
            last_pointer_activity: now,
            cursor_logical: None,
            hovered_button: None,
            hover_started: None,
            pressed_button: None,
            toolbar_bounds: Rect::default(),
            button_rects: Vec::new(),
            toolbar_opacity: if show_toolbar { 1.0 } else { 0.0 },
            last_tick: now,
            last_fps_sample: now,
            last_frame_count: 0,
            measured_fps: 0.0,
            hud_banner: None,
            transfer_hud: None,
            drop_hover: None,
            hud_bright_bg: false,
            toolbar_bright_bg: false,
            scratch_pixels: Vec::new(),
        }
    }

    pub fn set_hud(
        &mut self,
        dot: HudDotKind,
        label: impl Into<String>,
        detail: Option<String>,
        persistent: bool,
    ) {
        self.hud_banner = Some(HudBanner {
            dot,
            label: label.into(),
            detail,
            persistent,
            set_at: Instant::now(),
        });
    }

    pub fn set_transfer(
        &mut self,
        label: impl Into<String>,
        percent: Option<f32>,
        is_error: bool,
        hold_secs: Option<u64>,
    ) {
        self.transfer_hud = Some(TransferHudState {
            label: label.into(),
            percent,
            is_error,
            expires_at: hold_secs.map(|s| Instant::now() + Duration::from_secs(s)),
        });
    }

    pub fn clear_transfer(&mut self) {
        self.transfer_hud = None;
    }

    pub fn set_drop_hover(&mut self, file_count: usize) {
        if file_count == 0 {
            self.drop_hover = None;
        } else {
            self.drop_hover = Some(DropHoverState { file_count });
        }
    }

    pub fn on_pointer_moved(&mut self, lx: f32, ly: f32, lw: f32, lh: f32, landscape: bool) {
        self.cursor_logical = Some((lx, ly));
        self.last_pointer_activity = Instant::now();
        self.recompute_layout(lw, lh, landscape);
        let next_hover = self
            .button_rects
            .iter()
            .find(|b| b.rect.contains(lx, ly))
            .map(|b| b.action);
        if next_hover != self.hovered_button {
            self.hovered_button = next_hover;
            self.hover_started = next_hover.map(|_| Instant::now());
        }
        // Reveal immediately if moving near dock edge (64px) or over toolbar.
        let near_dock = if landscape {
            ly >= (lh - 64.0)
        } else {
            lx >= (lw - 64.0)
        };
        if near_dock || next_hover.is_some() {
            self.toolbar_opacity = self.toolbar_opacity.max(0.99);
        }
    }

    pub fn on_pointer_left(&mut self) {
        self.cursor_logical = None;
        self.hovered_button = None;
        self.hover_started = None;
        self.pressed_button = None;
    }

    pub fn on_mouse_down(&mut self, lx: f32, ly: f32) -> Option<ToolbarAction> {
        if !self.is_toolbar_interactive() {
            return None;
        }
        if !self.toolbar_bounds.contains(lx, ly) {
            return None;
        }
        self.last_pointer_activity = Instant::now();
        if let Some(btn) = self.button_rects.iter().find(|b| b.rect.contains(lx, ly)) {
            self.pressed_button = Some((btn.action, Instant::now()));
            return Some(btn.action);
        }
        None
    }

    pub fn on_mouse_up(&mut self) {
        self.pressed_button = None;
    }

    /// True if pointer is inside visible Toolbar hit-area so clicks must NOT become phone touches.
    pub fn blocks_phone_touch(&self, lx: f32, ly: f32) -> bool {
        self.is_toolbar_interactive() && self.toolbar_bounds.contains(lx, ly)
    }

    pub fn has_visible_overlay(&self) -> bool {
        self.toolbar_opacity > 0.02
            || self.hud_banner.is_some()
            || self.transfer_hud.is_some()
            || self.drop_hover.is_some()
            || self.show_diagnostics
    }

    pub fn is_toolbar_interactive(&self) -> bool {
        self.show_toolbar && self.toolbar_opacity > 0.15
    }

    /// Advances visibility fade/collapse/FPS timers; returns true if redraw should occur.
    pub fn tick(&mut self, input: MirrorOverlayInput, lw: f32, lh: f32) -> bool {
        let now = Instant::now();
        let dt = now
            .duration_since(self.last_tick)
            .as_secs_f32()
            .clamp(0.0, 0.1);
        self.last_tick = now;

        let fps_elapsed = now.duration_since(self.last_fps_sample).as_secs_f32();
        if fps_elapsed >= 0.5 {
            let delta = input.frame_count.saturating_sub(self.last_frame_count);
            self.measured_fps = delta as f32 / fps_elapsed;
            self.last_frame_count = input.frame_count;
            self.last_fps_sample = now;
        }

        if let Some(exp) = self.transfer_hud.as_ref().and_then(|t| t.expires_at) {
            if now >= exp {
                self.transfer_hud = None;
            }
        }

        self.recompute_layout(lw, lh, input.landscape);

        let tooltip_active = self.active_tooltip().is_some();
        let near_dock = self.cursor_logical.is_some_and(|(lx, ly)| {
            if input.landscape {
                ly >= (lh - 64.0)
            } else {
                lx >= (lw - 64.0)
            }
        });
        let keep_open = self.show_toolbar
            && (now.duration_since(self.last_pointer_activity) < Duration::from_millis(2500)
                || near_dock
                || tooltip_active
                || self.hovered_button.is_some()
                || self.transfer_hud.is_some());

        let prev_op = self.toolbar_opacity;
        if keep_open {
            self.toolbar_opacity = (self.toolbar_opacity + dt / 0.18).min(1.0);
        } else {
            self.toolbar_opacity = (self.toolbar_opacity - dt / 0.26).max(0.0);
        }

        let pulse_active = self
            .hud_banner
            .as_ref()
            .is_some_and(|b| b.dot == HudDotKind::WarningPulse);
        (self.toolbar_opacity - prev_op).abs() > 0.002 || pulse_active
    }

    fn active_tooltip(&self) -> Option<(ToolbarAction, Rect)> {
        let action = self.hovered_button?;
        let started = self.hover_started?;
        if started.elapsed() < Duration::from_millis(400) {
            return None;
        }
        let btn = self.button_rects.iter().find(|b| b.action == action)?;
        Some((action, btn.rect))
    }

    fn recompute_layout(&mut self, lw: f32, lh: f32, landscape: bool) {
        self.button_rects.clear();
        if !self.show_toolbar {
            self.toolbar_bounds = Rect::default();
            return;
        }
        let actions = [
            Some(ToolbarAction::Home),
            Some(ToolbarAction::Back),
            Some(ToolbarAction::Lock),
            Some(ToolbarAction::VolumeDown),
            Some(ToolbarAction::VolumeUp),
            None, // divider
            Some(ToolbarAction::Screenshot),
            Some(ToolbarAction::Rotate),
            Some(ToolbarAction::MuteAudio),
            Some(ToolbarAction::AlwaysOnTop),
            Some(ToolbarAction::Fullscreen),
        ];
        let btn_size = 36.0_f32;
        let btn_gap = 6.0_f32;
        let div_extent = 7.0_f32;
        let pad = 4.0_f32;
        let slide = (1.0 - self.toolbar_opacity) * 6.0;

        let main_len = pad * 2.0 + 10.0 * btn_size + 9.0 * btn_gap + div_extent;
        let cross = 44.0_f32;

        if landscape {
            let max_w = (lw - 24.0).max(200.0);
            let scale_fit = (max_w / main_len).min(1.0);
            let b = (btn_size * scale_fit).max(22.0);
            let g = btn_gap * scale_fit;
            let d = div_extent * scale_fit;
            let p = pad * scale_fit;
            let total_w = p * 2.0 + 10.0 * b + 9.0 * g + d;
            let tx = (lw - total_w) * 0.5;
            let ty = lh - 12.0 - cross + slide;
            self.toolbar_bounds = Rect::new(tx, ty, total_w, cross);

            let mut cur_x = tx + p;
            let by = ty + (cross - b) * 0.5;
            for item in actions {
                match item {
                    Some(action) => {
                        self.button_rects.push(ToolbarButtonRect {
                            rect: Rect::new(cur_x, by, b, b),
                            action,
                        });
                        cur_x += b + g;
                    }
                    None => {
                        cur_x += d;
                    }
                }
            }
        } else {
            let max_h = (lh - 32.0).max(200.0);
            let scale_fit = (max_h / main_len).min(1.0);
            let b = (btn_size * scale_fit).max(22.0);
            let g = btn_gap * scale_fit;
            let d = div_extent * scale_fit;
            let p = pad * scale_fit;
            let total_h = p * 2.0 + 10.0 * b + 9.0 * g + d;
            let tx = lw - 12.0 - cross + slide;
            let ty = (lh - total_h) * 0.5;
            self.toolbar_bounds = Rect::new(tx, ty, cross, total_h);

            let mut cur_y = ty + p;
            let bx = tx + (cross - b) * 0.5;
            for item in actions {
                match item {
                    Some(action) => {
                        self.button_rects.push(ToolbarButtonRect {
                            rect: Rect::new(bx, cur_y, b, b),
                            action,
                        });
                        cur_y += b + g;
                    }
                    None => {
                        cur_y += d;
                    }
                }
            }
        }
    }

    /// Composite Clear Liquid Glass Toolbar + HUD directly onto a live Linux XRGB framebuffer.
    pub fn composite_over_xrgb(
        &mut self,
        pixels: &mut [u32],
        width: usize,
        height: usize,
        scale: f32,
        input: MirrorOverlayInput,
    ) {
        let len = width * height;
        if pixels.len() < len || !self.has_visible_overlay() {
            return;
        }
        self.scratch_pixels.resize(len, 0);
        self.scratch_pixels.copy_from_slice(&pixels[..len]);
        let mut canvas = Canvas {
            width,
            height,
            scale: scale.max(0.5),
            pixels: std::mem::take(&mut self.scratch_pixels),
        };
        let lw = width as f32 / canvas.scale;
        let lh = height as f32 / canvas.scale;
        self.render_internal(&mut canvas, lw, lh, input, true);
        pixels[..len].copy_from_slice(&canvas.pixels[..len]);
        self.scratch_pixels = canvas.pixels;
    }

    /// Renders a transparent overlay canvas (for macOS Metal BGRA8Unorm compositing).
    pub fn render_transparent_overlay(
        &mut self,
        width: usize,
        height: usize,
        scale: f32,
        input: MirrorOverlayInput,
    ) -> Canvas {
        let mut canvas = Canvas::new_transparent(width, height, scale);
        let lw = width as f32 / canvas.scale;
        let lh = height as f32 / canvas.scale;
        self.render_internal(&mut canvas, lw, lh, input, false);
        canvas
    }

    fn draw_glass_pill(
        canvas: &mut Canvas,
        rect: Rect,
        radius: f32,
        material: GlassMaterial,
        state: GlassState,
        sample_live: bool,
        bright_hysteresis: Option<bool>,
    ) -> bool {
        if sample_live {
            canvas.draw_live_glass_rect(rect, radius, material, state)
        } else {
            canvas.draw_liquid_glass(rect, radius, material, state, None);
            bright_hysteresis.unwrap_or(false)
        }
    }

    fn render_internal(
        &mut self,
        canvas: &mut Canvas,
        lw: f32,
        lh: f32,
        input: MirrorOverlayInput,
        sample_live: bool,
    ) {
        self.recompute_layout(lw, lh, input.landscape);
        let now = Instant::now();

        // 1. Drop Target Overlay (when dragging files onto mirror window)
        if let Some(drop_state) = &self.drop_hover.clone() {
            let overlay_rect = Rect::new(24.0, 24.0, (lw - 48.0).max(80.0), (lh - 48.0).max(80.0));
            if sample_live {
                canvas.draw_live_glass_rect(
                    overlay_rect,
                    28.0,
                    GlassMaterial::Clear,
                    GlassState::with_shadow(self.glass_quality, false),
                );
            } else {
                canvas.fill_rounded_rect(
                    overlay_rect,
                    28.0,
                    ColorRgba::rgba(0.10, 0.14, 0.21, 0.44),
                );
            }
            canvas.stroke_dashed_rounded_rect(
                overlay_rect,
                28.0,
                1.5,
                6.0,
                palette::FROST.with_alpha(0.62),
            );
            let lbl = if drop_state.file_count <= 1 {
                "Drop to send to iPhone".to_string()
            } else {
                format!("Drop {} files to send to iPhone", drop_state.file_count)
            };
            canvas.draw_text_centered(
                &mut self.fonts,
                &lbl,
                lw * 0.5,
                lh * 0.5 - 8.0,
                14.5,
                true,
                palette::FROST,
            );
        }

        // 2. Top-Center Status HUD Pill (collapses to 10px status dot after 3s unless persistent warning)
        if let Some(banner) = self.hud_banner.clone() {
            let elapsed = now.duration_since(banner.set_at).as_secs_f32();
            let expanded = banner.persistent || elapsed < 3.0;
            let dot_col = match banner.dot {
                HudDotKind::Live => palette::LIVE_MINT,
                HudDotKind::WarningPulse => {
                    let pulse = 0.725 + 0.275 * (elapsed * std::f32::consts::TAU / 1.6).cos();
                    palette::SIGNAL_AMBER.with_alpha(pulse)
                }
                HudDotKind::Error => palette::EMBER_RED,
                HudDotKind::Info => palette::TIDE_BLUE,
            };

            let pill_rect = if expanded {
                let lw_txt = self.fonts.measure_text(&banner.label, 11.5, true);
                let det_w = banner
                    .detail
                    .as_ref()
                    .map(|d| self.fonts.measure_text_kind(d, 10.8, FontFaceKind::Mono) + 12.0)
                    .unwrap_or(0.0);
                let pw = (28.0 + lw_txt + det_w + 14.0).min(lw - 120.0).max(90.0);
                Rect::new((lw - pw) * 0.5, 16.0, pw, 32.0)
            } else {
                Rect::new((lw - 22.0) * 0.5, 16.0, 22.0, 22.0)
            };

            let bright = Self::draw_glass_pill(
                canvas,
                pill_rect,
                pill_rect.h * 0.5,
                GlassMaterial::Clear,
                GlassState::with_shadow(self.glass_quality, false),
                sample_live,
                Some(self.hud_bright_bg),
            );
            if sample_live {
                self.hud_bright_bg = bright;
            }
            let fg_primary = if bright {
                palette::INK_ON_BRIGHT
            } else {
                palette::FROST
            };
            let fg_secondary = if bright {
                palette::INK_ON_BRIGHT.with_alpha(0.70)
            } else {
                palette::MIST
            };

            if expanded {
                canvas.fill_circle(pill_rect.x + 15.0, pill_rect.y + 16.0, 4.0, dot_col);
                let label_w = self.fonts.measure_text(&banner.label, 11.5, true);
                let max_lw = (pill_rect.w - 34.0).max(30.0);
                let lbl = self
                    .fonts
                    .truncate_to_width(&banner.label, 11.5, true, max_lw);
                canvas.draw_text_shadowed(
                    &mut self.fonts,
                    &lbl,
                    pill_rect.x + 25.0,
                    pill_rect.y + 9.0,
                    11.5,
                    FontFaceKind::Bold,
                    fg_primary,
                    !bright,
                );
                if let Some(det) = &banner.detail {
                    let dx = pill_rect.x + 25.0 + label_w.min(max_lw) + 8.0;
                    if dx + 20.0 < pill_rect.x + pill_rect.w - 8.0 {
                        canvas.draw_text_shadowed(
                            &mut self.fonts,
                            det,
                            dx,
                            pill_rect.y + 9.5,
                            10.5,
                            FontFaceKind::Mono,
                            fg_secondary,
                            !bright,
                        );
                    }
                }
            } else {
                canvas.fill_circle(
                    pill_rect.x + pill_rect.w * 0.5,
                    pill_rect.y + pill_rect.h * 0.5,
                    4.5,
                    dot_col,
                );
            }
        }

        // 3. Bottom-Center Transfer HUD Pill (kept clear of horizontal landscape toolbar)
        if let Some(tr) = self.transfer_hud.clone() {
            let tw = self
                .fonts
                .measure_text_kind(&tr.label, 11.2, FontFaceKind::Mono);
            let pw = (tw + 32.0).clamp(180.0, (lw - 32.0).max(180.0));
            let bottom_margin =
                if input.landscape && self.show_toolbar && self.toolbar_opacity > 0.1 {
                    68.0
                } else {
                    16.0
                };
            let tr_rect = Rect::new((lw - pw) * 0.5, lh - bottom_margin - 40.0, pw, 40.0);
            let mat = if tr.is_error {
                GlassMaterial::Prominent(palette::EMBER_RED)
            } else {
                GlassMaterial::Clear
            };
            Self::draw_glass_pill(
                canvas,
                tr_rect,
                20.0,
                mat,
                GlassState::with_shadow(self.glass_quality, false),
                sample_live,
                None,
            );
            let lbl = self
                .fonts
                .truncate_to_width(&tr.label, 11.2, false, pw - 28.0);
            canvas.draw_text_shadowed(
                &mut self.fonts,
                &lbl,
                tr_rect.x + 14.0,
                tr_rect.y + 8.0,
                11.2,
                FontFaceKind::Mono,
                palette::FROST,
                true,
            );
            if let Some(pct) = tr.percent {
                let track = Rect::new(tr_rect.x + 14.0, tr_rect.y + 27.0, pw - 28.0, 4.0);
                canvas.fill_rounded_rect(track, 2.0, ColorRgba::white(0.14));
                let fill_w = (track.w * pct.clamp(0.0, 1.0)).max(6.0);
                canvas.fill_rounded_rect(
                    Rect::new(track.x, track.y, fill_w, track.h),
                    2.0,
                    palette::TIDE_BLUE,
                );
            }
        }

        // 4. Optional Diagnostics HUD (`Ctrl+D`)
        if self.show_diagnostics {
            let (fw, fh) = input.frame_size.unwrap_or((0, 0));
            let diag = format!(
                "fps {:.1} · {}x{} · {}",
                self.measured_fps,
                fw,
                fh,
                input.rotation.label()
            );
            let dw = self
                .fonts
                .measure_text_kind(&diag, 10.5, FontFaceKind::Mono)
                + 20.0;
            let drect = Rect::new(14.0, 16.0, dw.min(lw - 100.0), 26.0);
            Self::draw_glass_pill(
                canvas,
                drect,
                13.0,
                GlassMaterial::Clear,
                GlassState::with_shadow(self.glass_quality, false),
                sample_live,
                None,
            );
            canvas.draw_text_shadowed(
                &mut self.fonts,
                &diag,
                drect.x + 10.0,
                drect.y + 6.5,
                10.5,
                FontFaceKind::Mono,
                palette::FROST,
                true,
            );
        }

        // 5. Mirror Toolbar (vertical capsule right edge, horizontal capsule bottom in landscape)
        if self.show_toolbar && self.toolbar_opacity > 0.02 && self.toolbar_bounds.w > 1.0 {
            let tb = self.toolbar_bounds;
            let tb_bright = Self::draw_glass_pill(
                canvas,
                tb,
                22.0,
                GlassMaterial::Clear,
                GlassState {
                    press: 0.0,
                    hover: self.hovered_button.is_some(),
                    touch_logical: self.cursor_logical,
                    quality: self.glass_quality,
                    shadow: true,
                    high_contrast: false,
                },
                sample_live,
                Some(self.toolbar_bright_bg),
            );
            if sample_live {
                self.toolbar_bright_bg = tb_bright;
            }
            let glyph_ink = if tb_bright {
                palette::INK_ON_BRIGHT
            } else {
                palette::FROST
            };

            let divider_pos = self.button_rects.get(4).zip(self.button_rects.get(5));
            if let Some((b4, b5)) = divider_pos {
                if input.landscape {
                    let dx = (b4.rect.x + b4.rect.w + b5.rect.x) * 0.5;
                    canvas.draw_line_aa(
                        dx,
                        tb.y + 12.0,
                        dx,
                        tb.y + tb.h - 12.0,
                        1.0,
                        ColorRgba::white(0.14),
                    );
                } else {
                    let dy = (b4.rect.y + b4.rect.h + b5.rect.y) * 0.5;
                    canvas.draw_line_aa(
                        tb.x + 12.0,
                        dy,
                        tb.x + tb.w - 12.0,
                        dy,
                        1.0,
                        ColorRgba::white(0.14),
                    );
                }
            }

            for btn in &self.button_rects {
                let is_active = match btn.action {
                    ToolbarAction::MuteAudio => input.audio_muted,
                    ToolbarAction::AlwaysOnTop => input.always_on_top,
                    ToolbarAction::Fullscreen => input.fullscreen,
                    _ => false,
                };
                let is_hover = self.hovered_button == Some(btn.action);
                let is_pressed = self.pressed_button.is_some_and(|(a, t)| {
                    a == btn.action && t.elapsed() < Duration::from_millis(250)
                });

                if is_active {
                    canvas.fill_circle(
                        btn.rect.x + btn.rect.w * 0.5,
                        btn.rect.y + btn.rect.h * 0.5,
                        btn.rect.w * 0.44,
                        palette::TIDE_BLUE.with_alpha(0.36),
                    );
                    canvas.stroke_circle(
                        btn.rect.x + btn.rect.w * 0.5,
                        btn.rect.y + btn.rect.h * 0.5,
                        btn.rect.w * 0.44,
                        1.0,
                        palette::TIDE_BLUE.with_alpha(0.75),
                    );
                } else if is_pressed {
                    canvas.fill_circle(
                        btn.rect.x + btn.rect.w * 0.5,
                        btn.rect.y + btn.rect.h * 0.5,
                        btn.rect.w * 0.46,
                        ColorRgba::white(0.22),
                    );
                } else if is_hover {
                    canvas.fill_circle(
                        btn.rect.x + btn.rect.w * 0.5,
                        btn.rect.y + btn.rect.h * 0.5,
                        btn.rect.w * 0.44,
                        ColorRgba::white(0.12),
                    );
                }

                let cx = btn.rect.x + btn.rect.w * 0.5;
                let cy = btn.rect.y + btn.rect.h * 0.5;
                let icon_col = if is_active {
                    palette::TIDE_BLUE
                } else {
                    glyph_ink
                };
                match btn.action {
                    ToolbarAction::Home => canvas.draw_icon_home(cx, cy, 8.0, icon_col),
                    ToolbarAction::Back => canvas.draw_icon_back(cx, cy, 8.0, icon_col),
                    ToolbarAction::Lock => canvas.draw_icon_lock(cx, cy, 8.0, icon_col),
                    ToolbarAction::VolumeDown => {
                        canvas.draw_icon_volume(cx, cy, 8.0, false, icon_col)
                    }
                    ToolbarAction::VolumeUp => canvas.draw_icon_volume(cx, cy, 8.0, true, icon_col),
                    ToolbarAction::Screenshot => canvas.draw_icon_camera(cx, cy, 8.0, icon_col),
                    ToolbarAction::Rotate => canvas.draw_icon_rotate(cx, cy, 8.0, icon_col),
                    ToolbarAction::MuteAudio => {
                        canvas.draw_icon_mute(cx, cy, 8.0, input.audio_muted, icon_col)
                    }
                    ToolbarAction::AlwaysOnTop => canvas.draw_icon_pin(cx, cy, 8.0, icon_col),
                    ToolbarAction::Fullscreen => canvas.draw_icon_fullscreen(cx, cy, 8.0, icon_col),
                }
            }

            if let Some((action, btn_rect)) = self.active_tooltip() {
                let (label, shortcut) = action.tooltip();
                let lw_t = self.fonts.measure_text(label, 11.0, true);
                let sw_t = self
                    .fonts
                    .measure_text_kind(shortcut, 10.2, FontFaceKind::Mono);
                let tip_w = lw_t + sw_t + 28.0;
                let tip_h = 26.0;
                let tip_rect = if input.landscape {
                    Rect::new(
                        (btn_rect.x + btn_rect.w * 0.5 - tip_w * 0.5)
                            .clamp(8.0, (lw - tip_w - 8.0).max(8.0)),
                        tb.y - tip_h - 8.0,
                        tip_w,
                        tip_h,
                    )
                } else {
                    Rect::new(
                        (tb.x - tip_w - 8.0).max(8.0),
                        (btn_rect.y + (btn_rect.h - tip_h) * 0.5)
                            .clamp(8.0, (lh - tip_h - 8.0).max(8.0)),
                        tip_w,
                        tip_h,
                    )
                };
                Self::draw_glass_pill(
                    canvas,
                    tip_rect,
                    13.0,
                    GlassMaterial::Clear,
                    GlassState::with_shadow(self.glass_quality, false),
                    sample_live,
                    None,
                );
                canvas.draw_text_shadowed(
                    &mut self.fonts,
                    label,
                    tip_rect.x + 10.0,
                    tip_rect.y + 6.5,
                    11.0,
                    FontFaceKind::Bold,
                    palette::FROST,
                    true,
                );
                canvas.draw_text_shadowed(
                    &mut self.fonts,
                    shortcut,
                    tip_rect.x + 10.0 + lw_t + 8.0,
                    tip_rect.y + 7.0,
                    10.2,
                    FontFaceKind::Mono,
                    palette::MIST,
                    true,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolbar_blocks_phone_touches_when_visible_and_yields_outside() {
        let mut overlay = MirrorOverlay::new(true, GlassQuality::Full);
        overlay.recompute_layout(420.0, 750.0, false);
        let bounds = overlay.toolbar_bounds;
        assert!(overlay.blocks_phone_touch(bounds.x + 10.0, bounds.y + 10.0));
        // Click in the center of the phone screen must pass through to phone touch mapper.
        assert!(!overlay.blocks_phone_touch(210.0, 375.0));

        // Clicking a button triggers its exact action.
        let shot = overlay
            .button_rects
            .iter()
            .find(|b| b.action == ToolbarAction::Screenshot)
            .unwrap()
            .rect;
        assert_eq!(
            overlay.on_mouse_down(shot.x + 5.0, shot.y + 5.0),
            Some(ToolbarAction::Screenshot)
        );
    }

    #[test]
    fn transparent_overlay_exports_valid_bgra8_bytes() {
        let mut overlay = MirrorOverlay::new(true, GlassQuality::Full);
        overlay.set_hud(
            HudDotKind::Live,
            "iPhone SE · USB",
            Some("HEVC 60 fps".to_string()),
            false,
        );
        let canvas = overlay.render_transparent_overlay(
            420,
            750,
            1.0,
            MirrorOverlayInput {
                audio_muted: false,
                always_on_top: false,
                fullscreen: false,
                landscape: false,
                rotation: DisplayRotation::Portrait,
                frame_count: 10,
                frame_size: Some((1170, 2532)),
            },
        );
        let mut bgra = Vec::new();
        canvas.write_bgra8_bytes(&mut bgra);
        assert_eq!(bgra.len(), 420 * 750 * 4);
        assert!(bgra.chunks_exact(4).any(|px| px[3] > 0));
    }
}
