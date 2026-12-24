// language: Rust, file: src/ui/launcher.rs, target: Linux (Wayland & X11)
//! Liquid Glass Launcher UI for Linux, synchronized with `DESIGN.md`.

use crate::{
    airplay::rtsp::AirPlayResolution,
    notifications::{
        fallback_relay::{forward_notification_http, NotificationEngine},
        ipc::{decode_b64, DaemonToHostMessage, HostToDaemonMessage},
        linux_bluez::{
            inspect_bluez_status, solicit_ancs_advertisement, spawn_bluez_ancs_loop, BluezAncsEvent,
        },
        linux_desktop::LinuxDesktopNotifier,
        IosNotification, NotificationCategory, NotificationEventKind, NotificationFlags,
        NotificationSettings,
    },
    protocol::display_client::StreamBitratePreset,
    transport::device_scanner::TransportPreference,
    ui::{
        glass::{
            palette, BackdropCache, BlurBuffer, Canvas, ColorRgba, FontFaceKind, FontRenderer,
            GlassMaterial, GlassQuality, GlassState, Rect,
        },
        metal_renderer::MetalRenderer,
        tray::{
            spawn_linux_tray, LinuxTrayHandle, TrayCommand, TrayEvent, TrayMenuState,
            TrayNotificationSummary,
        },
    },
    updater::{
        check_github_updates, install_github_update, spawn_detached_relaunch, AvailableUpdate,
    },
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    env, fs,
    path::PathBuf,
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};
use winit::{
    application::ApplicationHandler,
    dpi::{LogicalPosition, LogicalSize},
    event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    keyboard::{Key, ModifiersState, NamedKey},
    window::{CursorIcon, Window, WindowId},
};

const WINDOW_WIDTH: f32 = 880.0;
const WINDOW_HEIGHT: f32 = 580.0;
const MIN_WIDTH: f32 = 520.0;
const MIN_HEIGHT: f32 = 480.0;
const SIDEBAR_WIDTH: f32 = 286.0;
const OUTER_PAD: f32 = 14.0;
const TOP_PAD: f32 = 14.0;
const PANEL_GAP: f32 = 14.0;

fn launcher_layout_rects(lw: f32, lh: f32) -> (bool, Rect, Rect) {
    if lw < 760.0 {
        let bar_rect = Rect::new(OUTER_PAD, TOP_PAD, (lw - OUTER_PAD * 2.0).max(280.0), 114.0);
        let stage_y = bar_rect.y + bar_rect.h + PANEL_GAP;
        let stage_rect = Rect::new(
            OUTER_PAD,
            stage_y,
            bar_rect.w,
            (lh - stage_y - OUTER_PAD).max(220.0),
        );
        (true, bar_rect, stage_rect)
    } else {
        let sidebar_rect = Rect::new(
            OUTER_PAD,
            TOP_PAD,
            SIDEBAR_WIDTH,
            (lh - TOP_PAD - OUTER_PAD).max(200.0),
        );
        let stage_x = sidebar_rect.x + sidebar_rect.w + PANEL_GAP;
        let stage_rect = Rect::new(
            stage_x,
            TOP_PAD,
            (lw - stage_x - OUTER_PAD).max(260.0),
            sidebar_rect.h,
        );
        (false, sidebar_rect, stage_rect)
    }
}

struct StaticPanelCache {
    width: usize,
    height: usize,
    scale_q100: u32,
    quality: GlassQuality,
    compact: bool,
    pixels: Vec<u32>,
}

impl StaticPanelCache {
    fn new() -> Self {
        Self {
            width: 0,
            height: 0,
            scale_q100: 0,
            quality: GlassQuality::Full,
            compact: false,
            pixels: Vec::new(),
        }
    }

    fn ensure(
        &mut self,
        backdrop: &BackdropCache,
        scale: f32,
        quality: GlassQuality,
        compact: bool,
        left_or_top: Rect,
        stage_rect: Rect,
    ) {
        let scale_q100 = (scale * 100.0).round() as u32;
        if self.width == backdrop.width
            && self.height == backdrop.height
            && self.scale_q100 == scale_q100
            && self.quality == quality
            && self.compact == compact
            && self.pixels.len() == backdrop.raw.len()
        {
            return;
        }
        self.width = backdrop.width;
        self.height = backdrop.height;
        self.scale_q100 = scale_q100;
        self.quality = quality;
        self.compact = compact;

        let mut canvas = Canvas::from_backing(
            std::mem::take(&mut self.pixels),
            backdrop.width,
            backdrop.height,
            scale,
        );
        canvas.from_backdrop(backdrop);
        let base_state = GlassState::with_shadow(quality, false);
        canvas.draw_liquid_glass(
            left_or_top,
            22.0,
            GlassMaterial::Regular,
            base_state,
            Some(&backdrop.blur),
        );
        canvas.draw_liquid_glass(
            stage_rect,
            22.0,
            GlassMaterial::Regular,
            base_state,
            Some(&backdrop.blur),
        );
        self.pixels = canvas.pixels;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LauncherSettings {
    #[serde(default)]
    pub transport: TransportPreference,
    #[serde(default = "default_true")]
    pub auto_rotate: bool,
    #[serde(default)]
    pub auto_connect: bool,
    #[serde(default = "default_true")]
    pub auto_check_updates: bool,
    #[serde(default)]
    pub stream_bitrate: StreamBitratePreset,
    #[serde(default)]
    pub airplay_resolution: AirPlayResolution,
    #[serde(default = "default_60")]
    pub airplay_fps: u32,
    #[serde(default = "default_true")]
    pub show_mirror_toolbar: bool,
    #[serde(default)]
    pub glass_quality: GlassQuality,
    #[serde(default)]
    pub notifications: NotificationSettings,
}

fn default_true() -> bool {
    true
}

fn default_60() -> u32 {
    60
}

impl Default for LauncherSettings {
    fn default() -> Self {
        Self {
            transport: TransportPreference::Auto,
            auto_rotate: true,
            auto_connect: false,
            auto_check_updates: true,
            stream_bitrate: StreamBitratePreset::Auto,
            airplay_resolution: AirPlayResolution::R1080p,
            airplay_fps: 60,
            show_mirror_toolbar: true,
            glass_quality: GlassQuality::Full,
            notifications: NotificationSettings::default(),
        }
    }
}

fn settings_file_path() -> Result<PathBuf> {
    let base = if let Some(xdg) = env::var_os("XDG_CONFIG_HOME") {
        PathBuf::from(xdg)
    } else {
        let home = env::var_os("HOME").context("HOME is not set")?;
        PathBuf::from(home).join(".config")
    };
    Ok(base.join("iphone-mirror").join("settings.json"))
}

fn load_launcher_settings() -> LauncherSettings {
    settings_file_path()
        .ok()
        .and_then(|p| fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_launcher_settings(settings: &LauncherSettings) {
    if let Ok(path) = settings_file_path() {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(settings) {
            if fs::write(&path, bytes).is_ok() {
                // Stores the notification relay bearer token.
                crate::fsutil::restrict_to_owner(&path);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct LauncherDevice {
    pub udid: String,
    pub connection_type: String,
    pub device_id: u32,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
}

impl LauncherDevice {
    pub fn id(&self) -> String {
        format!(
            "{}-{}-{}",
            self.platform.as_deref().unwrap_or("ios"),
            self.udid,
            self.connection_type
        )
    }

    pub fn is_android(&self) -> bool {
        self.platform.as_deref() == Some("android")
    }

    pub fn is_usb(&self) -> bool {
        self.connection_type == "usb"
    }

    pub fn is_network(&self) -> bool {
        self.connection_type == "network"
    }

    pub fn is_remote(&self) -> bool {
        self.host.is_some() && self.port.is_some()
    }

    pub fn connection_label(&self) -> &'static str {
        if self.is_usb() {
            "USB"
        } else if self.is_network() {
            "Wi-Fi"
        } else {
            "Other"
        }
    }

    fn is_uuid_like(value: &str) -> bool {
        let stripped: String = value.chars().filter(|c| *c != '-' && *c != ':').collect();
        stripped.len() >= 16 && stripped.chars().all(|c| c.is_ascii_hexdigit())
    }

    pub fn resolved_user_name(&self) -> String {
        if let Some(name) = &self.name {
            let trimmed = name.trim();
            if !trimmed.is_empty() && !Self::is_uuid_like(trimmed) {
                return trimmed.to_string();
            }
        }
        if let Some(host) = &self.host {
            let trimmed = host.trim_matches('.');
            let short = trimmed.strip_suffix(".local").unwrap_or(trimmed);
            if !short.is_empty() && !Self::is_uuid_like(short) {
                return short.to_string();
            }
        }
        let base = if self.is_android() {
            "Android"
        } else {
            "iPhone"
        };
        if self.is_usb() {
            format!("{base} (USB)")
        } else {
            format!("{base} (Wi-Fi)")
        }
    }

    pub fn display_name(&self) -> String {
        let user = self.resolved_user_name();
        if let Some(model) = &self.model {
            let m = model.trim();
            if !m.is_empty() {
                return format!("{user} · {m}");
            }
        }
        user
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NearbyDevice {
    pub name: String,
    pub service: String,
}

impl NearbyDevice {
    pub fn display_name(&self) -> String {
        let compact: String = self.name.chars().filter(|c| *c != '-').collect();
        if compact.len() >= 24 && compact.chars().all(|c| c.is_ascii_hexdigit()) {
            "Nearby iPhone".to_string()
        } else {
            self.name.clone()
        }
    }
}

pub fn filter_devices_for_transport(
    devices: &[LauncherDevice],
    transport: TransportPreference,
) -> Vec<LauncherDevice> {
    let mut seen_udids = BTreeSet::new();
    let mut seen_hosts = BTreeSet::new();
    let mut seen_names = BTreeSet::new();
    let mut out = Vec::new();
    for d in devices {
        let matches = match transport {
            TransportPreference::Auto | TransportPreference::Airplay => true,
            TransportPreference::Usb => d.is_usb(),
            TransportPreference::Wifi => d.is_network(),
        };
        if !matches {
            continue;
        }
        if !seen_udids.insert(d.udid.clone()) {
            continue;
        }
        if let Some(host) = &d.host {
            let host_key = host.trim_end_matches('.').to_ascii_lowercase();
            if !host_key.is_empty() && !seen_hosts.insert(host_key) {
                continue;
            }
        }
        if matches!(
            transport,
            TransportPreference::Auto | TransportPreference::Airplay
        ) {
            let name_key = format!(
                "{}:{}",
                d.platform.as_deref().unwrap_or("ios"),
                d.resolved_user_name().to_ascii_lowercase()
            );
            if !seen_names.insert(name_key) {
                continue;
            }
        }
        out.push(d.clone());
    }
    out
}

enum LauncherEvent {
    DevicesScanned {
        manual: bool,
        result: Result<Vec<LauncherDevice>, String>,
    },
    NearbyScanned(Vec<NearbyDevice>),
    UpdateChecked {
        silent: bool,
        result: Result<Option<AvailableUpdate>, String>,
        status: String,
    },
    UpdateInstallProgress(String),
    UpdateInstallFinished(Result<PathBuf, String>),
    BackendExited {
        exit_ok: bool,
        error_detail: Option<String>,
    },
    PairFinished(Result<String, String>),
    ScanRequested,
    BluezStatusUpdated(String),
    BluezAncs(BluezAncsEvent),
    Tray(TrayEvent),
    StreamActive,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HitAction {
    Refresh,
    OpenSettings,
    CloseSettings,
    ToggleNotificationsPanel,
    ToggleNotificationsEnabled,
    ToggleMuteWhileMirroring,
    ToggleHidePreviews,
    SendTestNotification,
    SolicitBluezAncs,
    ClearNotifications,
    SelectMode(TransportPreference),
    SelectDevice(String),
    PrimaryAction,
    PairWifi,
    CheckOrOpenUpdate,
    InstallUpdate,
    OpenUpdateReleasePage,
    DismissUpdate,
    ToggleAutoConnect,
    ToggleAutoRotate,
    ToggleAutoCheckUpdates,
    ToggleKeepInTray,
    ToggleShowMirrorToolbar,
    CycleGlassQuality,
    SettingsCheckUpdates,
    SettingsSelectTransport(TransportPreference),
    SettingsSelectBitrate(StreamBitratePreset),
    SettingsSelectAirplayRes(AirPlayResolution),
    SettingsToggleAirplayFps,
}

struct HitRegion {
    rect: Rect,
    action: HitAction,
}

fn mode_index(t: TransportPreference) -> f32 {
    match t {
        TransportPreference::Auto => 0.0,
        TransportPreference::Usb => 1.0,
        TransportPreference::Wifi => 2.0,
        TransportPreference::Airplay => 3.0,
    }
}

// ============================================================================
// Launcher Application State & Liquid Glass Rendering
// ============================================================================

struct LauncherApp {
    // Keep renderer declared before window so GPU/SHM resources drop while the surface is still alive.
    renderer: Option<MetalRenderer>,
    window: Option<Window>,
    fonts: FontRenderer,
    backdrop: BackdropCache,
    panel_cache: StaticPanelCache,
    frame_pixels: Vec<u32>,
    proxy: EventLoopProxy<LauncherEvent>,
    settings: LauncherSettings,
    devices: Vec<LauncherDevice>,
    nearby_devices: Vec<NearbyDevice>,
    selected_id: Option<String>,
    device_scroll: f32,
    is_scanning: bool,
    is_manual_scanning: bool,
    error: Option<String>,
    status_notice: Option<String>,
    available_update: Option<AvailableUpdate>,
    update_dismissed: bool,
    is_checking_updates: bool,
    is_installing_update: bool,
    update_failed_open_fallback: bool,
    update_status_message: Option<String>,
    backend_running: bool,
    backend_cancel: Option<tokio::sync::oneshot::Sender<()>>,
    did_auto_connect: bool,
    pairing_in_progress: bool,
    show_settings: bool,
    show_notifications_panel: bool,
    bluez_status: String,
    bluez_cp_tx: Option<tokio::sync::mpsc::UnboundedSender<Vec<u8>>>,
    desktop_notifier: LinuxDesktopNotifier,
    notification_engine: Option<NotificationEngine>,
    notification_history: Vec<IosNotification>,
    notifications_paused: bool,
    unread_notification_count: usize,
    tray_handle: Option<LinuxTrayHandle>,
    tray_watcher_ready: bool,
    background_started: bool,
    hidden_in_tray: bool,
    shown_tray_hint: bool,
    hovered_action: Option<HitAction>,
    pressed_action: Option<HitAction>,
    press_held: bool,
    press_amount: f32,
    thumb_pos: f32,
    thumb_vel: f32,
    last_anim_tick: Instant,
    next_anim_frame: Option<Instant>,
    hit_regions: Vec<HitRegion>,
    modifiers: ModifiersState,
    cursor_logical: Option<(f32, f32)>,
}

impl LauncherApp {
    fn new(proxy: EventLoopProxy<LauncherEvent>) -> Self {
        let settings = load_launcher_settings();
        let thumb_pos = mode_index(settings.transport);
        let notification_engine = NotificationEngine::new(settings.notifications.clone()).ok();
        Self {
            renderer: None,
            window: None,
            fonts: FontRenderer::new(),
            backdrop: BackdropCache::new(),
            panel_cache: StaticPanelCache::new(),
            frame_pixels: Vec::new(),
            proxy,
            settings,
            devices: Vec::new(),
            nearby_devices: Vec::new(),
            selected_id: None,
            device_scroll: 0.0,
            is_scanning: false,
            is_manual_scanning: false,
            error: None,
            status_notice: None,
            available_update: None,
            update_dismissed: false,
            is_checking_updates: false,
            is_installing_update: false,
            update_failed_open_fallback: false,
            update_status_message: None,
            backend_running: false,
            backend_cancel: None,
            did_auto_connect: false,
            pairing_in_progress: false,
            show_settings: false,
            show_notifications_panel: false,
            bluez_status: "Checking BlueZ ANCS status…".to_string(),
            bluez_cp_tx: None,
            desktop_notifier: LinuxDesktopNotifier::new(),
            notification_engine,
            notification_history: Vec::new(),
            notifications_paused: false,
            unread_notification_count: 0,
            tray_handle: None,
            tray_watcher_ready: false,
            background_started: false,
            hidden_in_tray: false,
            shown_tray_hint: false,
            hovered_action: None,
            pressed_action: None,
            press_held: false,
            press_amount: 0.0,
            thumb_pos,
            thumb_vel: 0.0,
            last_anim_tick: Instant::now(),
            next_anim_frame: None,
            hit_regions: Vec::new(),
            modifiers: ModifiersState::default(),
            cursor_logical: None,
        }
    }

    fn effective_glass_quality(&self, lw: f32, lh: f32) -> GlassQuality {
        let q = GlassQuality::from_env_or(self.settings.glass_quality);
        if q == GlassQuality::Full && lw.min(lh) < 480.0 {
            GlassQuality::Lite
        } else {
            q
        }
    }

    fn glass_state(
        &self,
        action: Option<&HitAction>,
        quality: GlassQuality,
        shadow: bool,
    ) -> GlassState {
        let hover = action.is_some() && self.hovered_action.as_ref() == action;
        let press = if action.is_some() && self.pressed_action.as_ref() == action {
            self.press_amount
        } else {
            0.0
        };
        GlassState {
            press,
            hover,
            touch_logical: self.cursor_logical,
            quality,
            shadow,
            high_contrast: false,
        }
    }

    fn is_animating(&self) -> bool {
        let target = mode_index(self.settings.transport);
        let thumb_moving = (self.thumb_pos - target).abs() > 0.005 || self.thumb_vel.abs() > 0.02;
        let press_moving = if self.press_held {
            self.press_amount < 0.99
        } else {
            self.press_amount > 0.005
        };
        thumb_moving || press_moving
    }

    fn step_physics(&mut self, elapsed: f32) -> bool {
        let mut changed = false;
        let target = mode_index(self.settings.transport);
        if (self.thumb_pos - target).abs() > 0.004 || self.thumb_vel.abs() > 0.015 {
            // Fixed-substep crisp liquid spring (~0.24s settle) resistant to slow-mo on stalls.
            let mut rem = elapsed.min(0.10);
            while rem > 0.0 {
                let dt = rem.min(0.008);
                rem -= dt;
                let accel = 520.0 * (target - self.thumb_pos) - 40.0 * self.thumb_vel;
                self.thumb_vel += accel * dt;
                self.thumb_pos += self.thumb_vel * dt;
            }
            if (self.thumb_pos - target).abs() <= 0.004 && self.thumb_vel.abs() <= 0.015 {
                self.thumb_pos = target;
                self.thumb_vel = 0.0;
            }
            changed = true;
        } else if (self.thumb_pos - target).abs() > 0.0 {
            self.thumb_pos = target;
            self.thumb_vel = 0.0;
        }

        if self.press_held {
            if self.press_amount < 1.0 {
                self.press_amount = (self.press_amount + elapsed / 0.075).min(1.0);
                changed = true;
            }
        } else if self.press_amount > 0.0 {
            self.press_amount = (self.press_amount - elapsed / 0.11).max(0.0);
            changed = true;
            if self.press_amount == 0.0 {
                self.pressed_action = None;
            }
        }
        changed
    }

    fn step_animations(&mut self, now: Instant) -> bool {
        let elapsed = now
            .duration_since(self.last_anim_tick)
            .as_secs_f32()
            .clamp(0.001, 0.10);
        self.last_anim_tick = now;
        self.step_physics(elapsed)
    }

    fn tray_menu_state(&self) -> TrayMenuState {
        let status_summary = if self.backend_running {
            "Mirroring active".to_string()
        } else if self.bluez_status.starts_with("ANCS active:") {
            self.bluez_status.clone()
        } else if self.settings.transport == TransportPreference::Airplay {
            "AirPlay ready".to_string()
        } else {
            "Discovery active".to_string()
        };
        let can_start = self.settings.transport == TransportPreference::Airplay
            || self.selected_device().is_some();
        let recent_notifications = self
            .notification_history
            .iter()
            .take(5)
            .map(|n| TrayNotificationSummary {
                uid: n.uid,
                headline: format!("{} • {}", n.app_display_name, n.title),
                bundle_id: n.app_bundle_id.clone(),
            })
            .collect();
        TrayMenuState {
            window_visible: self.window.is_some(),
            backend_running: self.backend_running,
            can_start,
            notifications_paused: self.notifications_paused,
            keep_in_tray: self.settings.notifications.keep_in_menu_bar,
            status_summary,
            unread_count: self.unread_notification_count,
            recent_notifications,
        }
    }

    fn sync_tray_state(&self) {
        if let Some(handle) = &self.tray_handle {
            handle.update(self.tray_menu_state());
        }
    }

    fn create_launcher_window(&mut self, event_loop: &ActiveEventLoop) -> bool {
        let attrs = Window::default_attributes()
            .with_title("iPhone Mirror")
            .with_inner_size(LogicalSize::new(WINDOW_WIDTH, WINDOW_HEIGHT))
            .with_min_inner_size(LogicalSize::new(MIN_WIDTH, MIN_HEIGHT));
        match event_loop.create_window(attrs) {
            Ok(window) => match MetalRenderer::new(&window) {
                Ok(renderer) => {
                    self.renderer = Some(renderer);
                    self.window = Some(window);
                    true
                }
                Err(err) => {
                    tracing::error!(%err, "Failed to initialize Linux launcher renderer");
                    false
                }
            },
            Err(err) => {
                tracing::error!(%err, "Failed to create launcher window");
                false
            }
        }
    }

    fn show_window(&mut self, event_loop: &ActiveEventLoop) {
        self.hidden_in_tray = false;
        self.unread_notification_count = 0;
        if let Some(window) = &self.window {
            window.set_visible(true);
            window.focus_window();
            self.request_redraw();
        } else if self.create_launcher_window(event_loop) {
            if let Some(window) = &self.window {
                window.focus_window();
            }
            self.render();
        }
        self.sync_tray_state();
    }

    fn hide_to_tray(&mut self) {
        self.hidden_in_tray = true;
        self.show_settings = false;
        // Drop renderer BEFORE window so Wayland/X11 handles remain valid during buffer teardown.
        self.renderer = None;
        self.window = None;
        self.hovered_action = None;
        self.hit_regions.clear();
        self.cursor_logical = None;
        if !self.shown_tray_hint {
            self.shown_tray_hint = true;
            let notice = IosNotification {
                uid: 0,
                event_kind: NotificationEventKind::Added,
                flags: NotificationFlags {
                    silent: true,
                    ..Default::default()
                },
                category: NotificationCategory::Other,
                app_bundle_id: "id.web.projectar.iphone-mirror".to_string(),
                app_display_name: "iPhone Mirror".to_string(),
                title: "Running in system tray".to_string(),
                subtitle: None,
                body: "Click the tray icon anytime to reopen.".to_string(),
                date: None,
                positive_label: None,
                negative_label: None,
                icon_png_path: None,
            };
            self.desktop_notifier.deliver(&notice);
        }
        self.sync_tray_state();
    }

    fn open_bundle_from_tray(&mut self, event_loop: &ActiveEventLoop, bundle_id: String) {
        if self.backend_running {
            if let Ok(exe) = env::current_exe() {
                let udid = self.selected_device().map(|d| d.udid);
                tokio::spawn(async move {
                    let mut cmd = tokio::process::Command::new(exe);
                    cmd.arg("launch-app");
                    if let Some(u) = udid {
                        cmd.args(["--udid", &u]);
                    }
                    cmd.arg(bundle_id);
                    cmd.stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null());
                    let _ = cmd.status().await;
                });
            }
            return;
        }
        self.show_window(event_loop);
    }

    fn refresh_bluez_status(&self) {
        let proxy = self.proxy.clone();
        tokio::spawn(async move {
            let status = inspect_bluez_status();
            let _ = proxy.send_event(LauncherEvent::BluezStatusUpdated(status.detail));
        });
    }

    fn sync_notification_settings(&mut self) {
        save_launcher_settings(&self.settings);
        if let Some(engine) = &mut self.notification_engine {
            let _ = engine.handle_host_message(
                HostToDaemonMessage::UpdateSettings {
                    settings: self.settings.notifications.clone(),
                },
                std::time::Instant::now(),
            );
        }
        self.sync_tray_state();
    }

    fn send_test_notification(&mut self) {
        if let Some(engine) = &mut self.notification_engine {
            let msgs = engine.handle_host_message(
                HostToDaemonMessage::SendTestNotification,
                std::time::Instant::now(),
            );
            self.process_daemon_outputs(msgs);
        }
    }

    fn process_daemon_outputs(&mut self, msgs: Vec<DaemonToHostMessage>) {
        let mut tray_dirty = false;
        for msg in msgs {
            match msg {
                DaemonToHostMessage::WriteControlPoint { bytes_b64 } => {
                    if let (Some(tx), Ok(bytes)) = (&self.bluez_cp_tx, decode_b64(&bytes_b64)) {
                        let _ = tx.send(bytes);
                    }
                }
                DaemonToHostMessage::DeliverNotification { notification } => {
                    if !self.notifications_paused {
                        self.desktop_notifier.deliver(&notification);
                    }
                    if self.window.is_none() {
                        self.unread_notification_count =
                            (self.unread_notification_count + 1).min(99);
                    }
                    if !self.settings.notifications.forward_http_url.is_empty() {
                        let url = self.settings.notifications.forward_http_url.clone();
                        let tok = self.settings.notifications.forward_http_token.clone();
                        let n = notification.clone();
                        tokio::spawn(async move {
                            let _ = forward_notification_http(&url, &tok, &n).await;
                        });
                    }
                    self.notification_history
                        .retain(|n| n.uid != notification.uid);
                    self.notification_history.insert(0, notification);
                    if self.notification_history.len() > 100 {
                        self.notification_history.truncate(100);
                    }
                    tray_dirty = true;
                }
                DaemonToHostMessage::RecordHistoryOnly { notification } => {
                    self.notification_history
                        .retain(|n| n.uid != notification.uid);
                    self.notification_history.insert(0, notification);
                    if self.notification_history.len() > 100 {
                        self.notification_history.truncate(100);
                    }
                    tray_dirty = true;
                }
                DaemonToHostMessage::RetractNotification { uid } => {
                    self.desktop_notifier.retract(uid);
                    self.notification_history.retain(|n| n.uid != uid);
                    tray_dirty = true;
                }
                DaemonToHostMessage::Status { message } => {
                    self.bluez_status = message;
                    tray_dirty = true;
                }
                _ => {}
            }
        }
        if tray_dirty {
            self.sync_tray_state();
        }
    }

    fn app_version_label() -> String {
        format!("v{}", env!("CARGO_PKG_VERSION"))
    }

    fn filtered_devices(&self) -> Vec<LauncherDevice> {
        filter_devices_for_transport(&self.devices, self.settings.transport)
    }

    fn selected_device(&self) -> Option<LauncherDevice> {
        let filtered = self.filtered_devices();
        if let Some(id) = &self.selected_id {
            if let Some(found) = filtered.iter().find(|d| &d.id() == id) {
                return Some(found.clone());
            }
        }
        filtered.into_iter().next()
    }

    fn sync_selection(&mut self) {
        let filtered = self.filtered_devices();
        let valid = self
            .selected_id
            .as_ref()
            .is_some_and(|id| filtered.iter().any(|d| &d.id() == id));
        if !valid {
            self.selected_id = filtered.first().map(LauncherDevice::id);
        }
    }

    fn trigger_scan(&mut self, manual: bool) {
        if self.is_scanning {
            return;
        }
        self.is_scanning = true;
        if manual {
            self.is_manual_scanning = true;
            self.request_redraw();
        }
        let proxy = self.proxy.clone();
        tokio::spawn(async move {
            let started = std::time::Instant::now();
            let devices_res = scan_devices_json().await;
            if manual {
                let elapsed = started.elapsed();
                let min_visual = std::time::Duration::from_millis(550);
                if elapsed < min_visual {
                    tokio::time::sleep(min_visual - elapsed).await;
                }
            }
            let _ = proxy.send_event(LauncherEvent::DevicesScanned {
                manual,
                result: devices_res,
            });
            let nearby = scan_nearby_avahi().await;
            let _ = proxy.send_event(LauncherEvent::NearbyScanned(nearby));
        });
    }

    fn trigger_update_check(&mut self, silent: bool) {
        if self.is_checking_updates || self.is_installing_update {
            return;
        }
        self.is_checking_updates = true;
        self.update_failed_open_fallback = false;
        if !silent {
            self.update_status_message = Some("Checking GitHub releases…".to_string());
        }
        self.request_redraw();
        let proxy = self.proxy.clone();
        tokio::spawn(async move {
            let (result, status) = check_github_updates().await;
            let _ = proxy.send_event(LauncherEvent::UpdateChecked {
                silent,
                result,
                status,
            });
        });
    }

    fn trigger_update_install(&mut self) {
        if self.is_installing_update {
            return;
        }
        let Some(update) = self.available_update.clone() else {
            return;
        };
        self.is_installing_update = true;
        self.update_failed_open_fallback = false;
        self.error = None;
        self.update_status_message = Some(format!("Downloading v{}…", update.version));
        self.request_redraw();
        let proxy = self.proxy.clone();
        tokio::spawn(async move {
            let progress_proxy = proxy.clone();
            let result = install_github_update(&update, true, move |msg| {
                let _ = progress_proxy
                    .send_event(LauncherEvent::UpdateInstallProgress(msg.to_string()));
            })
            .await
            .map_err(|e| e.to_string());
            let _ = proxy.send_event(LauncherEvent::UpdateInstallFinished(result));
        });
    }

    fn start_pair_wifi(&mut self, udid: String) {
        if self.pairing_in_progress {
            return;
        }
        self.pairing_in_progress = true;
        self.error = None;
        self.status_notice = Some("Pairing Wi-Fi… Accept the prompt on your iPhone.".to_string());
        self.request_redraw();
        let proxy = self.proxy.clone();
        tokio::spawn(async move {
            let res = run_pair_subcommand(&udid).await;
            let _ = proxy.send_event(LauncherEvent::PairFinished(res));
        });
    }

    fn start_mirror_session(&mut self) {
        if self.backend_running {
            return;
        }
        let selected = self.selected_device();
        if self.settings.transport != TransportPreference::Airplay && selected.is_none() {
            return;
        }
        let Ok(exe) = env::current_exe() else {
            self.error = Some("Could not locate the iphone-mirror executable.".to_string());
            self.request_redraw();
            return;
        };

        let bitrate_str = match self.settings.stream_bitrate {
            StreamBitratePreset::Auto => "auto",
            StreamBitratePreset::High => "high",
            StreamBitratePreset::Balanced => "balanced",
            StreamBitratePreset::Saver => "saver",
        };
        let airplay_res_str = match self.settings.airplay_resolution {
            AirPlayResolution::R720p => "720p",
            AirPlayResolution::R1080p => "1080p",
            AirPlayResolution::R1440p => "1440p",
            AirPlayResolution::R2160p => "4k",
        };
        let airplay_fps_str = if self.settings.airplay_fps <= 30 {
            "30"
        } else {
            "60"
        };

        let mut cmd = tokio::process::Command::new(exe);
        let glass_str = match GlassQuality::from_env_or(self.settings.glass_quality) {
            GlassQuality::Full => "full",
            GlassQuality::Lite => "lite",
            GlassQuality::Off => "off",
        };
        cmd.arg("mirror")
            .env("IPHONE_MIRROR_SESSION_WORKER", "1")
            .env(
                "IPHONE_MIRROR_AUTO_ROTATE",
                if self.settings.auto_rotate { "1" } else { "0" },
            )
            .env(
                "IPHONE_MIRROR_SHOW_TOOLBAR",
                if self.settings.show_mirror_toolbar {
                    "1"
                } else {
                    "0"
                },
            )
            .env("IPHONE_MIRROR_GLASS", glass_str)
            .env("IPHONE_MIRROR_STREAM_BITRATE", bitrate_str)
            .env("IPHONE_MIRROR_AIRPLAY_RESOLUTION", airplay_res_str)
            .env("IPHONE_MIRROR_AIRPLAY_FPS", airplay_fps_str)
            .kill_on_drop(true);

        if self.settings.transport == TransportPreference::Airplay {
            cmd.env("IPHONE_MIRROR_TRANSPORT", "airplay");
            if let Some(dev) = &selected {
                cmd.env("IPHONE_MIRROR_UDID", &dev.udid);
                if dev.is_remote() {
                    if let (Some(host), Some(port)) = (&dev.host, dev.port) {
                        cmd.env("IPHONE_MIRROR_WIFI_HOST", host);
                        cmd.env("IPHONE_MIRROR_WIFI_PORT", port.to_string());
                        cmd.env(
                            "IPHONE_MIRROR_WIFI_NAME",
                            dev.name.as_deref().unwrap_or(&dev.udid),
                        );
                        cmd.env("IPHONE_MIRROR_WIFI_IDENTIFIER", &dev.udid);
                    }
                }
            }
        } else if let Some(dev) = &selected {
            cmd.env("IPHONE_MIRROR_UDID", &dev.udid);
            cmd.env(
                "IPHONE_MIRROR_PLATFORM",
                if dev.is_android() { "android" } else { "ios" },
            );
            cmd.env(
                "IPHONE_MIRROR_TRANSPORT",
                if dev.is_network() { "wifi" } else { "usb" },
            );
            if dev.is_remote() {
                if let (Some(host), Some(port)) = (&dev.host, dev.port) {
                    cmd.env("IPHONE_MIRROR_WIFI_HOST", host);
                    cmd.env("IPHONE_MIRROR_WIFI_PORT", port.to_string());
                    cmd.env(
                        "IPHONE_MIRROR_WIFI_NAME",
                        dev.name.as_deref().unwrap_or(&dev.udid),
                    );
                    cmd.env("IPHONE_MIRROR_WIFI_IDENTIFIER", &dev.udid);
                }
            } else {
                cmd.env_remove("IPHONE_MIRROR_WIFI_HOST");
                cmd.env_remove("IPHONE_MIRROR_WIFI_PORT");
                cmd.env_remove("IPHONE_MIRROR_WIFI_NAME");
                cmd.env_remove("IPHONE_MIRROR_WIFI_IDENTIFIER");
            }
        }

        let log_path = env::temp_dir().join("iphone-mirror-backend.log");
        if let Ok(log_file) = fs::File::create(&log_path) {
            if let Ok(err_file) = log_file.try_clone() {
                cmd.stdout(Stdio::from(log_file));
                cmd.stderr(Stdio::from(err_file));
            }
        }

        match cmd.spawn() {
            Ok(mut child) => {
                let (cancel_tx, mut cancel_rx) = tokio::sync::oneshot::channel();
                self.backend_cancel = Some(cancel_tx);
                self.backend_running = true;
                self.error = None;
                self.status_notice =
                    Some("Mirror session active — waiting for iPhone video stream…".to_string());
                let proxy = self.proxy.clone();
                let watch_log_path = log_path.clone();
                tokio::spawn(async move {
                    let mut stream_tick = tokio::time::interval(Duration::from_millis(400));
                    stream_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    let mut stream_active_sent = false;
                    let exit_ok = loop {
                        tokio::select! {
                            status = child.wait() => break status.map(|s| s.success()).unwrap_or(false),
                            _ = &mut cancel_rx => {
                                let _ = child.kill().await;
                                let _ = child.wait().await;
                                break true;
                            }
                            _ = stream_tick.tick(), if !stream_active_sent => {
                                if let Ok(text) = fs::read_to_string(&watch_log_path) {
                                    if text.contains("Presenting Metal frame") {
                                        stream_active_sent = true;
                                        let _ = proxy.send_event(LauncherEvent::StreamActive);
                                    }
                                }
                            }
                        }
                    };
                    let error_detail = if exit_ok {
                        None
                    } else {
                        fs::read_to_string(&log_path)
                            .ok()
                            .map(|text| {
                                text.lines()
                                    .rev()
                                    .take(2)
                                    .collect::<Vec<_>>()
                                    .into_iter()
                                    .rev()
                                    .collect::<Vec<_>>()
                                    .join(" ")
                            })
                            .filter(|s| !s.trim().is_empty())
                    };
                    let _ = proxy.send_event(LauncherEvent::BackendExited {
                        exit_ok,
                        error_detail,
                    });
                });
                self.request_redraw();
            }
            Err(err) => {
                self.error = Some(format!("Couldn't start the mirror session: {err}"));
                self.request_redraw();
            }
        }
    }

    fn stop_mirror_session(&mut self) {
        if let Some(cancel) = self.backend_cancel.take() {
            let _ = cancel.send(());
        }
    }

    fn open_update_url(&self) {
        if let Some(update) = &self.available_update {
            let _ = std::process::Command::new("xdg-open")
                .arg(&update.url)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
        }
    }

    fn handle_action(&mut self, action: HitAction) {
        match action {
            HitAction::Refresh => self.trigger_scan(true),
            HitAction::OpenSettings => {
                self.show_settings = true;
            }
            HitAction::CloseSettings => {
                self.show_settings = false;
            }
            HitAction::ToggleNotificationsPanel => {
                self.show_notifications_panel = !self.show_notifications_panel;
                if self.show_notifications_panel {
                    self.refresh_bluez_status();
                }
            }
            HitAction::ToggleNotificationsEnabled => {
                self.settings.notifications.enabled = !self.settings.notifications.enabled;
                self.sync_notification_settings();
            }
            HitAction::ToggleMuteWhileMirroring => {
                self.settings.notifications.mute_while_mirroring =
                    !self.settings.notifications.mute_while_mirroring;
                self.sync_notification_settings();
            }
            HitAction::ToggleHidePreviews => {
                self.settings.notifications.hide_previews =
                    !self.settings.notifications.hide_previews;
                self.sync_notification_settings();
            }
            HitAction::SendTestNotification => {
                self.send_test_notification();
            }
            HitAction::SolicitBluezAncs => {
                let proxy = self.proxy.clone();
                tokio::spawn(async move {
                    let _ = solicit_ancs_advertisement();
                    let status = inspect_bluez_status();
                    let _ = proxy.send_event(LauncherEvent::BluezStatusUpdated(status.detail));
                });
            }
            HitAction::ClearNotifications => {
                self.notification_history.clear();
                self.unread_notification_count = 0;
                self.sync_tray_state();
            }
            HitAction::SelectMode(mode) => {
                self.settings.transport = mode;
                save_launcher_settings(&self.settings);
                self.sync_selection();
                if mode == TransportPreference::Airplay {
                    self.error = None;
                }
                self.sync_tray_state();
            }
            HitAction::SelectDevice(id) => {
                self.selected_id = Some(id);
                self.sync_tray_state();
            }
            HitAction::PrimaryAction => {
                if self.backend_running {
                    self.stop_mirror_session();
                } else {
                    self.start_mirror_session();
                }
                self.sync_tray_state();
            }
            HitAction::PairWifi => {
                if let Some(dev) = self
                    .selected_device()
                    .filter(LauncherDevice::is_usb)
                    .or_else(|| self.devices.iter().find(|d| d.is_usb()).cloned())
                {
                    self.start_pair_wifi(dev.udid);
                } else {
                    self.error = Some(
                        "Connect your iPhone or Android phone via USB cable first.".to_string(),
                    );
                }
            }
            HitAction::CheckOrOpenUpdate => {
                if self.available_update.is_some() {
                    self.trigger_update_install();
                } else {
                    self.trigger_update_check(false);
                }
            }
            HitAction::InstallUpdate => {
                self.trigger_update_install();
            }
            HitAction::OpenUpdateReleasePage => {
                self.open_update_url();
            }
            HitAction::DismissUpdate => {
                self.update_dismissed = true;
            }
            HitAction::ToggleAutoConnect => {
                self.settings.auto_connect = !self.settings.auto_connect;
                save_launcher_settings(&self.settings);
            }
            HitAction::ToggleAutoRotate => {
                self.settings.auto_rotate = !self.settings.auto_rotate;
                save_launcher_settings(&self.settings);
            }
            HitAction::ToggleAutoCheckUpdates => {
                self.settings.auto_check_updates = !self.settings.auto_check_updates;
                save_launcher_settings(&self.settings);
            }
            HitAction::ToggleKeepInTray => {
                self.settings.notifications.keep_in_menu_bar =
                    !self.settings.notifications.keep_in_menu_bar;
                self.sync_notification_settings();
            }
            HitAction::ToggleShowMirrorToolbar => {
                self.settings.show_mirror_toolbar = !self.settings.show_mirror_toolbar;
                save_launcher_settings(&self.settings);
            }
            HitAction::CycleGlassQuality => {
                self.settings.glass_quality = self.settings.glass_quality.cycle();
                save_launcher_settings(&self.settings);
            }
            HitAction::SettingsCheckUpdates => {
                self.trigger_update_check(false);
            }
            HitAction::SettingsSelectTransport(mode) => {
                self.settings.transport = mode;
                save_launcher_settings(&self.settings);
                self.sync_selection();
            }
            HitAction::SettingsSelectBitrate(preset) => {
                self.settings.stream_bitrate = preset;
                save_launcher_settings(&self.settings);
            }
            HitAction::SettingsSelectAirplayRes(res) => {
                self.settings.airplay_resolution = res;
                save_launcher_settings(&self.settings);
            }
            HitAction::SettingsToggleAirplayFps => {
                self.settings.airplay_fps = if self.settings.airplay_fps <= 30 {
                    60
                } else {
                    30
                };
                save_launcher_settings(&self.settings);
            }
        }
        if self.is_animating() {
            let now = Instant::now();
            // Apply an immediate initial step so click frames already glide cleanly.
            self.step_physics(0.014);
            self.last_anim_tick = now;
            self.next_anim_frame = Some(now + Duration::from_millis(16));
        }
        self.request_redraw();
    }

    fn request_redraw(&self) {
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }

    fn render(&mut self) {
        let (phys, scale) = {
            let Some(window) = &self.window else { return };
            if self.renderer.is_none() {
                return;
            }
            (
                window.inner_size(),
                (window.scale_factor() as f32).clamp(0.75, 3.0),
            )
        };
        if phys.width == 0 || phys.height == 0 {
            return;
        }
        let lw = (phys.width as f32 / scale).max(320.0);
        let lh = (phys.height as f32 / scale).max(240.0);

        let w = phys.width as usize;
        let h = phys.height as usize;
        self.backdrop.ensure(w, h, scale);
        let blur = Arc::clone(&self.backdrop.blur);
        let quality = self.effective_glass_quality(lw, lh);
        let (compact, primary_panel, stage_rect) = launcher_layout_rects(lw, lh);
        self.panel_cache.ensure(
            &self.backdrop,
            scale,
            quality,
            compact,
            primary_panel,
            stage_rect,
        );

        let mut canvas = Canvas::from_backing(std::mem::take(&mut self.frame_pixels), w, h, scale);
        if self.panel_cache.pixels.len() == canvas.pixels.len() {
            canvas.pixels.copy_from_slice(&self.panel_cache.pixels);
        } else {
            canvas.from_backdrop(&self.backdrop);
        }
        self.hit_regions.clear();

        if compact {
            self.draw_compact_topbar(&mut canvas, primary_panel, quality, &blur);
        } else {
            self.draw_sidebar(&mut canvas, primary_panel, quality, &blur);
        }
        if self.show_notifications_panel {
            self.draw_notifications_stage(&mut canvas, stage_rect, quality, &blur);
        } else {
            self.draw_stage(&mut canvas, stage_rect, quality, &blur);
        }

        if self.show_settings {
            self.draw_settings_modal(&mut canvas, lw, lh, quality, &blur);
        }

        if let Some(renderer) = &self.renderer {
            if let Err(err) = renderer.present_xrgb(&canvas.pixels, phys.width, phys.height) {
                tracing::warn!(%err, "Failed to present launcher frame");
            }
        }
        self.frame_pixels = canvas.pixels;
    }

    fn draw_compact_topbar(
        &mut self,
        c: &mut Canvas,
        panel: Rect,
        quality: GlassQuality,
        blur: &BlurBuffer,
    ) {
        let pad = 16.0;
        let ix = panel.x + pad;
        let iw = panel.w - pad * 2.0;
        let y = panel.y + 14.0;

        c.draw_icon_iphone(ix + 7.0, y + 12.0, 15.0, 1.4, palette::FROST);
        c.draw_text(
            &mut self.fonts,
            "iPhone Mirror",
            ix + 21.0,
            y + 4.0,
            14.0,
            true,
            palette::FROST,
        );

        self.draw_header_icon_buttons(c, ix + iw, y, quality, blur);

        let sel_rect = Rect::new(ix, y + 38.0, iw, 46.0);
        self.draw_transport_selector(c, sel_rect, quality, blur);
    }

    fn draw_header_icon_buttons(
        &mut self,
        c: &mut Canvas,
        right_x: f32,
        y: f32,
        quality: GlassQuality,
        blur: &crate::ui::glass::BlurBuffer,
    ) {
        let refresh_rect = Rect::new(right_x - 28.0, y - 2.0, 28.0, 28.0);
        let settings_rect = Rect::new(right_x - 62.0, y - 2.0, 28.0, 28.0);
        let bell_rect = Rect::new(right_x - 96.0, y - 2.0, 28.0, 28.0);

        let bell_mat = if self.show_notifications_panel {
            GlassMaterial::Prominent(palette::TIDE_BLUE)
        } else {
            GlassMaterial::Clear
        };
        let bell_state =
            self.glass_state(Some(&HitAction::ToggleNotificationsPanel), quality, false);
        c.draw_liquid_glass(bell_rect, 14.0, bell_mat, bell_state, Some(blur));
        c.draw_icon_bell(
            bell_rect.x + 14.0,
            bell_rect.y + 14.0,
            5.5,
            if self.settings.notifications.enabled {
                palette::FROST
            } else {
                palette::HAZE
            },
        );
        self.hit_regions.push(HitRegion {
            rect: bell_rect,
            action: HitAction::ToggleNotificationsPanel,
        });

        let settings_state = self.glass_state(Some(&HitAction::OpenSettings), quality, false);
        c.draw_liquid_glass(
            settings_rect,
            14.0,
            GlassMaterial::Clear,
            settings_state,
            Some(blur),
        );
        c.draw_icon_gear(
            settings_rect.x + 14.0,
            settings_rect.y + 14.0,
            5.5,
            palette::FROST,
        );
        self.hit_regions.push(HitRegion {
            rect: settings_rect,
            action: HitAction::OpenSettings,
        });

        let refresh_mat = if self.is_manual_scanning {
            GlassMaterial::Prominent(palette::TIDE_BLUE)
        } else {
            GlassMaterial::Clear
        };
        let refresh_state = self.glass_state(Some(&HitAction::Refresh), quality, false);
        c.draw_liquid_glass(refresh_rect, 14.0, refresh_mat, refresh_state, Some(blur));
        c.draw_icon_refresh(
            refresh_rect.x + 14.0,
            refresh_rect.y + 14.0,
            5.0,
            if self.is_manual_scanning {
                palette::TIDE_BLUE
            } else {
                palette::FROST
            },
        );
        self.hit_regions.push(HitRegion {
            rect: refresh_rect,
            action: HitAction::Refresh,
        });
    }

    fn draw_transport_selector(
        &mut self,
        c: &mut Canvas,
        selector_rect: Rect,
        quality: GlassQuality,
        blur: &crate::ui::glass::BlurBuffer,
    ) {
        c.fill_rounded_rect(
            selector_rect,
            13.0,
            palette::CONTACT_SHADOW.with_alpha(0.28),
        );
        c.stroke_rounded_rect_gradient(
            selector_rect,
            13.0,
            1.0,
            ColorRgba::white(0.08),
            ColorRgba::white(0.14),
        );

        let modes = [
            (TransportPreference::Auto, "Auto"),
            (TransportPreference::Usb, "USB"),
            (TransportPreference::Wifi, "Wi-Fi"),
            (TransportPreference::Airplay, "AirPlay"),
        ];
        let seg_gap = 4.0;
        let inner_seg_w = (selector_rect.w - 8.0 - seg_gap * 3.0) / 4.0;
        let thumb_x = selector_rect.x + 4.0 + self.thumb_pos * (inner_seg_w + seg_gap);
        let thumb_rect = Rect::new(thumb_x, selector_rect.y + 4.0, inner_seg_w, 38.0);

        let mut hovered_seg = None;
        for (idx, (mode, _)) in modes.iter().enumerate() {
            let sx = selector_rect.x + 4.0 + idx as f32 * (inner_seg_w + seg_gap);
            let seg = Rect::new(sx, selector_rect.y + 4.0, inner_seg_w, 38.0);
            if *mode != self.settings.transport
                && self.hovered_action == Some(HitAction::SelectMode(*mode))
            {
                hovered_seg = Some(seg);
            }
        }

        c.draw_liquid_merge_thumb(
            thumb_rect,
            hovered_seg,
            12.0,
            10.0,
            GlassMaterial::Regular,
            self.glass_state(
                Some(&HitAction::SelectMode(self.settings.transport)),
                quality,
                false,
            ),
            Some(blur),
        );

        for (idx, (mode, label)) in modes.iter().enumerate() {
            let sx = selector_rect.x + 4.0 + idx as f32 * (inner_seg_w + seg_gap);
            let seg = Rect::new(sx, selector_rect.y + 4.0, inner_seg_w, 38.0);
            let is_selected = self.settings.transport == *mode;
            let action = HitAction::SelectMode(*mode);
            let icon_col = if is_selected {
                palette::TIDE_BLUE
            } else {
                palette::MIST
            };
            let text_col = if is_selected {
                palette::FROST
            } else {
                palette::MIST
            };
            let icx = seg.x + seg.w * 0.5;
            let icy = seg.y + 12.0;
            match mode {
                TransportPreference::Auto => c.draw_icon_sparkles(icx, icy, 4.8, icon_col),
                TransportPreference::Usb => c.draw_icon_usb(icx, icy, 5.2, icon_col),
                TransportPreference::Wifi => c.draw_icon_wifi(icx, icy, 5.4, icon_col),
                TransportPreference::Airplay => c.draw_icon_airplay(icx, icy, 10.5, 1.3, icon_col),
            }
            c.draw_text_centered(
                &mut self.fonts,
                label,
                icx,
                seg.y + 21.0,
                10.2,
                is_selected,
                text_col,
            );
            self.hit_regions.push(HitRegion { rect: seg, action });
        }
    }

    fn draw_sidebar(
        &mut self,
        c: &mut Canvas,
        panel: Rect,
        quality: GlassQuality,
        blur: &BlurBuffer,
    ) {
        let pad = 16.0;
        let ix = panel.x + pad;
        let iw = panel.w - pad * 2.0;
        let mut y = panel.y + pad;

        c.draw_icon_iphone(ix + 7.0, y + 12.0, 15.0, 1.4, palette::FROST);
        c.draw_text(
            &mut self.fonts,
            "iPhone Mirror",
            ix + 21.0,
            y + 4.0,
            15.0,
            true,
            palette::FROST,
        );
        self.draw_header_icon_buttons(c, ix + iw, y, quality, blur);

        y += 38.0;
        self.draw_transport_selector(c, Rect::new(ix, y, iw, 46.0), quality, blur);
        y += 60.0;

        let selected = self.selected_device();
        if self.settings.transport == TransportPreference::Airplay {
            let card = Rect::new(ix, y, iw, 54.0);
            c.draw_liquid_glass(
                card,
                14.0,
                GlassMaterial::Clear,
                GlassState::nested(quality, false, 0.0),
                Some(blur),
            );
            c.draw_icon_airplay(card.x + 19.0, card.y + 27.0, 14.0, 1.4, palette::TIDE_BLUE);
            c.draw_text(
                &mut self.fonts,
                "AirPlay Receiver Mode",
                card.x + 36.0,
                card.y + 10.0,
                11.8,
                true,
                palette::FROST,
            );
            let sub = if let Some(dev) = &selected {
                format!("Hybrid HID ready via {}", dev.display_name())
            } else {
                "Standard H.264 wireless receiver".to_string()
            };
            let sub_trunc = self.fonts.truncate_to_width(&sub, 10.3, false, iw - 46.0);
            c.draw_text(
                &mut self.fonts,
                &sub_trunc,
                card.x + 36.0,
                card.y + 28.0,
                10.3,
                false,
                palette::MIST,
            );
            y += 66.0;
        }

        let filtered = self.filtered_devices();
        let mut seen_nearby = BTreeSet::new();
        let unique_nearby: Vec<NearbyDevice> = self
            .nearby_devices
            .iter()
            .filter(|n| seen_nearby.insert(n.display_name().to_ascii_lowercase()))
            .cloned()
            .collect();

        let footer_h = 40.0;
        let nearby_h = if filtered.is_empty()
            && self.settings.transport != TransportPreference::Usb
            && !unique_nearby.is_empty()
        {
            22.0 + (unique_nearby.len().min(3) as f32) * 32.0
        } else {
            0.0
        };
        let list_bottom = panel.y + panel.h - pad - footer_h - nearby_h - 8.0;

        if filtered.is_empty() {
            let icon_cy = y + 20.0;
            if self.settings.transport == TransportPreference::Airplay {
                c.draw_icon_wifi(ix + 12.0, icon_cy, 10.0, palette::MIST);
            } else {
                c.draw_icon_iphone(ix + 10.0, icon_cy, 20.0, 1.3, palette::MIST);
            }
            let title = if self.settings.transport == TransportPreference::Airplay {
                "No wired/paired iPhone"
            } else {
                "No device found"
            };
            c.draw_text(
                &mut self.fonts,
                title,
                ix,
                y + 36.0,
                12.8,
                true,
                palette::FROST,
            );
            let hint = match self.settings.transport {
                TransportPreference::Airplay => {
                    "Start the receiver directly, then pick iPhone Mirror in Control Center."
                }
                TransportPreference::Wifi => {
                    "Connect once via cable and tap Pair Wi-Fi to mirror wirelessly."
                }
                _ => "Connect via USB, or pair once for Wi-Fi mirroring.",
            };
            let lines = self.fonts.wrap_lines(hint, 11.2, false, iw);
            for (li, line) in lines.iter().enumerate() {
                c.draw_text(
                    &mut self.fonts,
                    line,
                    ix,
                    y + 56.0 + li as f32 * 15.0,
                    11.2,
                    false,
                    palette::MIST,
                );
            }
        } else {
            // Section header groups the device list and shows the live count.
            c.draw_text(
                &mut self.fonts,
                "DEVICES",
                ix + 2.0,
                y,
                9.5,
                true,
                palette::HAZE,
            );
            let count = filtered.len().to_string();
            let chip_w = (self.fonts.measure_text(&count, 9.5, true) + 14.0).max(20.0);
            let chip = Rect::new(ix + iw - chip_w, y - 3.0, chip_w, 15.0);
            c.fill_rounded_rect(chip, 7.0, ColorRgba::white(0.07));
            c.draw_text_centered(
                &mut self.fonts,
                &count,
                chip.x + chip.w * 0.5,
                y,
                9.5,
                true,
                palette::MIST,
            );
            let list_top = y + 22.0;

            let row_h = 54.0;
            let row_gap = 6.0;
            let total_h = filtered.len() as f32 * (row_h + row_gap) - row_gap;
            let avail_h = (list_bottom - list_top).max(row_h);
            let max_scroll = (total_h - avail_h).max(0.0);
            self.device_scroll = self.device_scroll.clamp(0.0, max_scroll);

            let mut ry = list_top - self.device_scroll;
            for (idx, dev) in filtered.iter().enumerate() {
                if ry + row_h >= list_top - 2.0 && ry <= list_bottom {
                    let row_rect = Rect::new(ix, ry, iw, row_h);
                    let is_sel = selected.as_ref().is_some_and(|s| s.id() == dev.id());
                    let action = HitAction::SelectDevice(dev.id());
                    let is_hover = self.hovered_action.as_ref() == Some(&action);
                    if is_sel {
                        c.draw_liquid_glass(
                            row_rect,
                            14.0,
                            GlassMaterial::Regular,
                            self.glass_state(Some(&action), quality, false),
                            Some(blur),
                        );
                        // Accent rail marks the active mirror target at a glance.
                        let rail =
                            Rect::new(row_rect.x + 5.0, row_rect.y + 13.0, 3.0, row_h - 26.0);
                        c.fill_rounded_rect(rail, 2.0, palette::TIDE_BLUE);
                    } else {
                        if is_hover {
                            c.fill_rounded_rect(row_rect, 12.0, ColorRgba::white(0.05));
                        }
                        if idx > 0 {
                            c.draw_line_aa(
                                row_rect.x + 8.0,
                                row_rect.y - 3.0,
                                row_rect.x + row_rect.w - 8.0,
                                row_rect.y - 3.0,
                                1.0,
                                ColorRgba::white(0.06),
                            );
                        }
                    }

                    c.fill_circle(
                        row_rect.x + 26.0,
                        row_rect.y + 27.0,
                        15.0,
                        ColorRgba::white(if is_sel { 0.14 } else { 0.06 }),
                    );
                    let badge_col = if is_sel {
                        palette::TIDE_BLUE
                    } else {
                        palette::MIST
                    };
                    if dev.is_usb() {
                        c.draw_icon_usb(row_rect.x + 26.0, row_rect.y + 27.0, 6.8, badge_col);
                    } else {
                        c.draw_icon_wifi(row_rect.x + 26.0, row_rect.y + 27.0, 6.8, badge_col);
                    }

                    let title =
                        self.fonts
                            .truncate_to_width(&dev.display_name(), 12.4, true, iw - 118.0);
                    c.draw_text(
                        &mut self.fonts,
                        &title,
                        row_rect.x + 50.0,
                        row_rect.y + 11.0,
                        12.4,
                        true,
                        palette::FROST,
                    );
                    c.draw_text(
                        &mut self.fonts,
                        dev.connection_label(),
                        row_rect.x + 50.0,
                        row_rect.y + 29.0,
                        10.8,
                        false,
                        palette::MIST,
                    );

                    // Codec badge pill (Mono Caption on Clear capsule)
                    let codec_lbl = if dev.is_android() { "H.264" } else { "HEVC" };
                    let badge_w = self
                        .fonts
                        .measure_text_kind(codec_lbl, 9.5, FontFaceKind::Mono)
                        + 10.0;
                    let badge_rect = Rect::new(
                        row_rect.x + iw - 22.0 - badge_w,
                        row_rect.y + 19.0,
                        badge_w,
                        16.0,
                    );
                    c.fill_rounded_rect(badge_rect, 8.0, ColorRgba::white(0.08));
                    c.draw_text_kind(
                        &mut self.fonts,
                        codec_lbl,
                        badge_rect.x + 5.0,
                        badge_rect.y + 3.0,
                        9.5,
                        FontFaceKind::Mono,
                        palette::MIST,
                    );

                    c.fill_circle(
                        row_rect.x + iw - 12.0,
                        row_rect.y + 27.0,
                        3.0,
                        if is_sel {
                            palette::LIVE_MINT
                        } else {
                            palette::HAZE
                        },
                    );
                    self.hit_regions.push(HitRegion {
                        rect: row_rect,
                        action,
                    });
                }
                ry += row_h + row_gap;
            }
        }

        if nearby_h > 0.0 {
            let mut ny = panel.y + panel.h - pad - footer_h - nearby_h;
            c.draw_text(
                &mut self.fonts,
                "Discovered on Wi-Fi",
                ix,
                ny,
                10.8,
                true,
                palette::MIST,
            );
            ny += 18.0;
            for nearby in unique_nearby.iter().take(3) {
                c.draw_icon_wifi(ix + 7.0, ny + 10.0, 5.5, palette::TIDE_BLUE);
                let name =
                    self.fonts
                        .truncate_to_width(&nearby.display_name(), 11.0, true, iw - 24.0);
                c.draw_text(
                    &mut self.fonts,
                    &name,
                    ix + 20.0,
                    ny + 1.0,
                    11.0,
                    true,
                    palette::FROST,
                );
                c.draw_text(
                    &mut self.fonts,
                    "Avahi / Bonjour active",
                    ix + 20.0,
                    ny + 15.0,
                    9.4,
                    false,
                    palette::HAZE,
                );
                ny += 30.0;
            }
        }

        let fy = panel.y + panel.h - pad - 28.0;
        let status_dot = if self.is_manual_scanning {
            palette::TIDE_BLUE
        } else if self.error.is_none() {
            palette::LIVE_MINT
        } else {
            palette::SIGNAL_AMBER
        };
        c.fill_circle(ix + 4.0, fy + 6.0, 3.0, status_dot);
        let status_txt = if self.is_manual_scanning {
            "Scanning…"
        } else if self.settings.transport == TransportPreference::Airplay {
            "AirPlay ready"
        } else {
            "Discovery active"
        };
        c.draw_text(
            &mut self.fonts,
            status_txt,
            ix + 12.0,
            fy - 1.0,
            10.5,
            false,
            palette::MIST,
        );
        let ver_label = Self::app_version_label();
        c.draw_text_kind(
            &mut self.fonts,
            &ver_label,
            ix,
            fy + 14.0,
            10.2,
            FontFaceKind::Mono,
            palette::HAZE,
        );

        let upd_label = if self.is_installing_update {
            Some("Updating…".to_string())
        } else {
            self.available_update
                .as_ref()
                .map(|u| format!("v{}", u.version))
        };
        let pill_w = if let Some(lbl) = &upd_label {
            self.fonts.measure_text_kind(lbl, 10.0, FontFaceKind::Mono) + 26.0
        } else {
            28.0
        };
        let upd_rect = Rect::new(ix + iw - pill_w, fy + 2.0, pill_w, 24.0);
        let upd_mat = if self.available_update.is_some() {
            GlassMaterial::Prominent(palette::TIDE_BLUE)
        } else {
            GlassMaterial::Clear
        };
        c.draw_liquid_glass(
            upd_rect,
            12.0,
            upd_mat,
            self.glass_state(Some(&HitAction::CheckOrOpenUpdate), quality, false),
            Some(blur),
        );
        c.draw_icon_refresh(
            upd_rect.x + 14.0,
            upd_rect.y + 12.0,
            4.5,
            if self.is_checking_updates || self.is_installing_update {
                palette::HAZE
            } else {
                palette::FROST
            },
        );
        if let Some(lbl) = &upd_label {
            c.draw_text_kind(
                &mut self.fonts,
                lbl,
                upd_rect.x + 22.0,
                upd_rect.y + 5.5,
                10.0,
                FontFaceKind::Mono,
                palette::FROST,
            );
        }
        if !self.is_installing_update {
            self.hit_regions.push(HitRegion {
                rect: upd_rect,
                action: HitAction::CheckOrOpenUpdate,
            });
        }
    }

    fn draw_stage(
        &mut self,
        c: &mut Canvas,
        panel: Rect,
        quality: GlassQuality,
        blur: &BlurBuffer,
    ) {
        let pad = 32.0;
        let cx = panel.x + panel.w * 0.5;
        let iw = panel.w - pad * 2.0;

        // Update Banner
        if let Some(update) = self.available_update.clone() {
            if !self.update_dismissed {
                let banner = Rect::new(panel.x + pad, panel.y + 22.0, iw, 36.0);
                c.draw_liquid_glass(
                    banner,
                    14.0,
                    GlassMaterial::Clear,
                    GlassState::nested(quality, false, 0.0),
                    Some(blur),
                );
                c.draw_icon_sparkles(banner.x + 18.0, banner.y + 18.0, 5.0, palette::TIDE_BLUE);
                let msg = if self.is_installing_update {
                    self.update_status_message
                        .clone()
                        .unwrap_or_else(|| format!("Updating to v{}…", update.version))
                } else if self.update_failed_open_fallback {
                    format!(
                        "Update v{} failed — retry or open release page",
                        update.version
                    )
                } else {
                    format!("Update available: v{}", update.version)
                };
                let reserve_right =
                    if self.update_failed_open_fallback && !self.is_installing_update {
                        188.0
                    } else {
                        128.0
                    };
                let trunc_msg = self.fonts.truncate_to_width(
                    &msg,
                    12.0,
                    true,
                    (banner.w - 36.0 - reserve_right).max(80.0),
                );
                c.draw_text(
                    &mut self.fonts,
                    &trunc_msg,
                    banner.x + 30.0,
                    banner.y + 10.0,
                    12.0,
                    true,
                    palette::FROST,
                );

                if !self.is_installing_update {
                    let close_rect =
                        Rect::new(banner.x + banner.w - 28.0, banner.y + 6.0, 22.0, 24.0);
                    c.draw_icon_close(close_rect.x + 11.0, close_rect.y + 12.0, 4.0, palette::MIST);
                    self.hit_regions.push(HitRegion {
                        rect: close_rect,
                        action: HitAction::DismissUpdate,
                    });
                }

                if self.is_installing_update {
                    let badge = Rect::new(banner.x + banner.w - 102.0, banner.y + 6.0, 90.0, 24.0);
                    c.fill_rounded_rect(badge, 12.0, palette::TIDE_BLUE.with_alpha(0.40));
                    c.draw_text_centered(
                        &mut self.fonts,
                        "Updating…",
                        badge.x + badge.w * 0.5,
                        badge.y + 5.0,
                        11.2,
                        true,
                        palette::FROST,
                    );
                } else if self.update_failed_open_fallback {
                    let open_rect =
                        Rect::new(banner.x + banner.w - 118.0, banner.y + 6.0, 84.0, 24.0);
                    let open_hover = self.hovered_action == Some(HitAction::OpenUpdateReleasePage);
                    c.fill_rounded_rect(
                        open_rect,
                        12.0,
                        palette::FROST.with_alpha(if open_hover { 0.20 } else { 0.12 }),
                    );
                    c.draw_directional_rim_only(open_rect, 12.0, 8.0, 2.0, 0.45, 0.0);
                    c.draw_text_centered(
                        &mut self.fonts,
                        "Open Page",
                        open_rect.x + open_rect.w * 0.5,
                        open_rect.y + 5.0,
                        11.0,
                        true,
                        palette::FROST,
                    );
                    self.hit_regions.push(HitRegion {
                        rect: open_rect,
                        action: HitAction::OpenUpdateReleasePage,
                    });

                    let retry_rect =
                        Rect::new(banner.x + banner.w - 180.0, banner.y + 6.0, 56.0, 24.0);
                    let retry_hover = self.hovered_action == Some(HitAction::InstallUpdate);
                    c.fill_rounded_rect(
                        retry_rect,
                        12.0,
                        palette::TIDE_BLUE.with_alpha(if retry_hover { 0.92 } else { 0.78 }),
                    );
                    c.draw_directional_rim_only(retry_rect, 12.0, 8.0, 2.0, 0.65, 0.0);
                    c.draw_text_centered(
                        &mut self.fonts,
                        "Retry",
                        retry_rect.x + retry_rect.w * 0.5,
                        retry_rect.y + 5.0,
                        11.0,
                        true,
                        palette::FROST,
                    );
                    self.hit_regions.push(HitRegion {
                        rect: retry_rect,
                        action: HitAction::InstallUpdate,
                    });
                } else {
                    let dl_rect =
                        Rect::new(banner.x + banner.w - 114.0, banner.y + 6.0, 78.0, 24.0);
                    let dl_hover = self.hovered_action == Some(HitAction::InstallUpdate);
                    c.fill_rounded_rect(
                        dl_rect,
                        12.0,
                        palette::TIDE_BLUE.with_alpha(if dl_hover { 0.92 } else { 0.78 }),
                    );
                    c.draw_directional_rim_only(dl_rect, 12.0, 8.0, 2.0, 0.65, 0.0);
                    c.draw_text_centered(
                        &mut self.fonts,
                        "Update",
                        dl_rect.x + dl_rect.w * 0.5,
                        dl_rect.y + 5.0,
                        11.2,
                        true,
                        palette::FROST,
                    );
                    self.hit_regions.push(HitRegion {
                        rect: dl_rect,
                        action: HitAction::InstallUpdate,
                    });
                }
            }
        }

        let selected = self.selected_device();
        let stage_cy = panel.y + panel.h * 0.43;

        if self.settings.transport == TransportPreference::Airplay {
            c.draw_radial_glow(cx, stage_cy - 76.0, 8.0, 74.0, palette::TIDE_ORB);
            c.draw_icon_airplay(cx, stage_cy - 74.0, 60.0, 2.5, palette::FROST);
            c.draw_text_centered(
                &mut self.fonts,
                "AirPlay H.264 Receiver",
                cx,
                stage_cy - 18.0,
                24.0,
                true,
                palette::FROST,
            );
            let desc = "Open Control Center -> Screen Mirroring on your iPhone and select \"iPhone Mirror\".";
            let lines = self.fonts.wrap_lines(desc, 12.8, false, iw.min(390.0));
            for (i, line) in lines.iter().enumerate() {
                c.draw_text_centered(
                    &mut self.fonts,
                    line,
                    cx,
                    stage_cy + 18.0 + i as f32 * 18.0,
                    12.8,
                    false,
                    palette::MIST,
                );
            }

            let pill_text = if let Some(dev) = &selected {
                format!(
                    "Hybrid touch & keyboard enabled via {}",
                    dev.connection_label()
                )
            } else {
                "Video + Audio mode (connect USB/Wi-Fi once to add touch control)".to_string()
            };
            let pill_w = (self.fonts.measure_text(&pill_text, 11.2, true) + 32.0).min(iw);
            let pill_rect = Rect::new(cx - pill_w * 0.5, stage_cy + 64.0, pill_w, 28.0);
            c.draw_liquid_glass(
                pill_rect,
                14.0,
                GlassMaterial::Clear,
                GlassState::nested(quality, false, 0.0),
                Some(blur),
            );
            let truncated = self
                .fonts
                .truncate_to_width(&pill_text, 11.2, true, pill_w - 20.0);
            c.draw_text_centered(
                &mut self.fonts,
                &truncated,
                cx,
                pill_rect.y + 7.0,
                11.2,
                true,
                palette::FROST,
            );

            let btn_title = if self.backend_running {
                "Stop Receiver"
            } else {
                "Start AirPlay Receiver"
            };
            self.draw_primary_button(c, cx, stage_cy + 114.0, btn_title, quality, blur);
        } else if let Some(dev) = selected {
            c.draw_radial_glow(cx, stage_cy - 76.0, 8.0, 78.0, palette::TIDE_ORB);
            let phone_frame = Rect::new(cx - 24.0, stage_cy - 115.0, 48.0, 78.0);
            c.draw_directional_rim_only(phone_frame, 12.0, 10.0, 3.0, 0.85, 0.0);
            c.draw_icon_iphone(cx, stage_cy - 76.0, 74.0, 2.2, palette::FROST);
            if dev.is_network() {
                c.draw_icon_wifi(cx + 36.0, stage_cy - 104.0, 9.0, palette::TIDE_BLUE);
            }
            c.draw_text_centered(
                &mut self.fonts,
                "Ready to mirror",
                cx,
                stage_cy - 14.0,
                24.5,
                true,
                palette::FROST,
            );
            let codec_label = if dev.is_android() { "H.264" } else { "HEVC" };
            let dev_sub = format!("{} · {}", dev.display_name(), dev.connection_label());
            let sub_max = (iw - 58.0).max(120.0);
            let sub_trunc = self.fonts.truncate_to_width(&dev_sub, 12.8, false, sub_max);
            let sub_w = self.fonts.measure_text(&sub_trunc, 12.8, false);
            let codec_w = self
                .fonts
                .measure_text_kind(codec_label, 10.2, FontFaceKind::Mono)
                + 14.0;
            let row_w = sub_w + 8.0 + codec_w;
            let row_x = cx - row_w * 0.5;
            c.draw_text(
                &mut self.fonts,
                &sub_trunc,
                row_x,
                stage_cy + 20.0,
                12.8,
                false,
                palette::MIST,
            );
            let badge_rect = Rect::new(row_x + sub_w + 8.0, stage_cy + 18.5, codec_w, 18.0);
            c.fill_rounded_rect(badge_rect, 9.0, palette::TIDE_BLUE.with_alpha(0.16));
            c.draw_directional_rim_only(badge_rect, 9.0, 6.0, 1.8, 0.45, 0.0);
            let badge_tw = self
                .fonts
                .measure_text_kind(codec_label, 10.2, FontFaceKind::Mono);
            c.draw_text_kind(
                &mut self.fonts,
                codec_label,
                badge_rect.x + (badge_rect.w - badge_tw) * 0.5,
                badge_rect.y + 3.5,
                10.2,
                FontFaceKind::Mono,
                palette::TIDE_BLUE,
            );

            let btn_title = if self.backend_running {
                "Disconnect"
            } else {
                "Start Mirroring"
            };
            self.draw_primary_button(c, cx, stage_cy + 62.0, btn_title, quality, blur);

            let has_usb = self.devices.iter().any(|d| d.is_usb());
            if !self.backend_running
                && (has_usb || self.settings.transport == TransportPreference::Wifi)
            {
                let pair_label = if self.pairing_in_progress {
                    "Pairing Wi-Fi…"
                } else {
                    "Pair Wi-Fi via USB"
                };
                let pw = self.fonts.measure_text(pair_label, 11.5, true) + 28.0;
                let pair_rect = Rect::new(cx - pw * 0.5, stage_cy + 118.0, pw, 28.0);
                let state = self.glass_state(Some(&HitAction::PairWifi), quality, false);
                c.draw_liquid_glass(pair_rect, 14.0, GlassMaterial::Clear, state, Some(blur));
                c.draw_text_centered(
                    &mut self.fonts,
                    pair_label,
                    cx,
                    pair_rect.y + 7.0,
                    11.5,
                    true,
                    if has_usb {
                        palette::FROST
                    } else {
                        palette::HAZE
                    },
                );
                if has_usb && !self.pairing_in_progress {
                    self.hit_regions.push(HitRegion {
                        rect: pair_rect,
                        action: HitAction::PairWifi,
                    });
                }
            }
        } else {
            // Delicate rim-lit glass outlines replacing heavy flat placeholders
            c.draw_radial_glow(cx, stage_cy - 66.0, 6.0, 68.0, palette::DUSK_ORB);
            let back_phone = Rect::new(cx - 8.0, stage_cy - 98.0, 40.0, 66.0);
            let front_phone = Rect::new(cx - 32.0, stage_cy - 104.0, 42.0, 70.0);
            c.draw_directional_rim_only(back_phone, 11.0, 8.0, 2.5, 0.45, 0.0);
            c.draw_icon_iphone(cx + 12.0, stage_cy - 65.0, 56.0, 1.8, palette::HAZE);
            c.draw_directional_rim_only(front_phone, 12.0, 10.0, 3.0, 0.85, 0.0);
            c.draw_icon_iphone(cx - 11.0, stage_cy - 69.0, 58.0, 2.0, palette::MIST);
            c.draw_text_centered(
                &mut self.fonts,
                "Connect a Phone",
                cx,
                stage_cy - 8.0,
                24.0,
                true,
                palette::FROST,
            );
            let desc =
                "Connect via USB, or pair once for Wi-Fi mirroring. Also supports Android USB Debugging & AirPlay.";
            let lines = self.fonts.wrap_lines(desc, 12.8, false, iw.min(390.0));
            for (i, line) in lines.iter().enumerate() {
                c.draw_text_centered(
                    &mut self.fonts,
                    line,
                    cx,
                    stage_cy + 28.0 + i as f32 * 18.0,
                    12.8,
                    false,
                    palette::MIST,
                );
            }
            let has_usb = self.devices.iter().any(|d| d.is_usb());
            if has_usb || self.settings.transport == TransportPreference::Wifi {
                let pair_label = if self.pairing_in_progress {
                    "Pairing Wi-Fi…"
                } else {
                    "Pair Wi-Fi via USB"
                };
                let pw = self.fonts.measure_text(pair_label, 11.5, true) + 28.0;
                let pair_rect = Rect::new(cx - pw * 0.5, stage_cy + 88.0, pw, 28.0);
                let state = self.glass_state(Some(&HitAction::PairWifi), quality, false);
                c.draw_liquid_glass(pair_rect, 14.0, GlassMaterial::Clear, state, Some(blur));
                c.draw_text_centered(
                    &mut self.fonts,
                    pair_label,
                    cx,
                    pair_rect.y + 7.0,
                    11.5,
                    true,
                    if has_usb {
                        palette::FROST
                    } else {
                        palette::HAZE
                    },
                );
                if has_usb && !self.pairing_in_progress {
                    self.hit_regions.push(HitRegion {
                        rect: pair_rect,
                        action: HitAction::PairWifi,
                    });
                }
            }
        }

        // Error or Status Notice Banner
        let banner_msg = self
            .error
            .as_ref()
            .map(|e| (true, e.clone()))
            .or_else(|| self.status_notice.as_ref().map(|s| (false, s.clone())));
        if let Some((is_err, text)) = banner_msg {
            let max_bw = iw.min(430.0);
            let lines = self.fonts.wrap_lines(&text, 11.8, false, max_bw - 28.0);
            let line_count = lines.len().min(3);
            let bh = 16.0 + line_count as f32 * 16.0;
            let by = panel.y + panel.h - pad - bh;
            let brect = Rect::new(cx - max_bw * 0.5, by, max_bw, bh);
            let tint = if is_err {
                palette::EMBER_RED
            } else {
                palette::TIDE_BLUE
            };
            c.draw_liquid_glass(
                brect,
                14.0,
                GlassMaterial::Prominent(tint),
                GlassState::nested(quality, false, 0.0),
                Some(blur),
            );
            for (i, line) in lines.iter().take(3).enumerate() {
                c.draw_text_centered(
                    &mut self.fonts,
                    line,
                    cx,
                    brect.y + 8.0 + i as f32 * 16.0,
                    11.8,
                    false,
                    palette::FROST,
                );
            }
        }
    }

    fn draw_notifications_stage(
        &mut self,
        c: &mut Canvas,
        panel: Rect,
        quality: GlassQuality,
        blur: &BlurBuffer,
    ) {
        let pad = 22.0;
        let ix = panel.x + pad;
        let iw = panel.w - pad * 2.0;
        let mut y = panel.y + pad;

        c.draw_icon_bell(ix + 10.0, y + 10.0, 6.5, palette::TIDE_BLUE);
        c.draw_text(
            &mut self.fonts,
            "iPhone Notifications",
            ix + 24.0,
            y + 1.0,
            16.5,
            true,
            palette::FROST,
        );

        let close_rect = Rect::new(ix + iw - 24.0, y, 24.0, 24.0);
        let close_state =
            self.glass_state(Some(&HitAction::ToggleNotificationsPanel), quality, false);
        c.draw_liquid_glass(
            close_rect,
            12.0,
            GlassMaterial::Clear,
            close_state,
            Some(blur),
        );
        c.draw_icon_close(
            close_rect.x + 12.0,
            close_rect.y + 12.0,
            4.2,
            palette::FROST,
        );
        self.hit_regions.push(HitRegion {
            rect: close_rect,
            action: HitAction::ToggleNotificationsPanel,
        });

        y += 38.0;
        let status_card = Rect::new(ix, y, iw, 92.0);
        c.fill_rounded_rect(status_card, 14.0, palette::CHROME_BODY.with_alpha(0.36));
        c.draw_directional_rim_only(status_card, 14.0, 8.0, 2.2, 0.50, 0.0);

        let lower_bluez = self.bluez_status.to_ascii_lowercase();
        let dot_col = if lower_bluez.contains("connected")
            || lower_bluez.contains("subscribed")
            || lower_bluez.contains("active")
        {
            palette::LIVE_MINT
        } else {
            palette::SIGNAL_AMBER
        };
        c.fill_circle(ix + 17.0, y + 18.0, 3.5, dot_col);
        let bluez_line = self
            .fonts
            .truncate_to_width(&self.bluez_status, 12.0, true, iw - 38.0);
        c.draw_text(
            &mut self.fonts,
            &bluez_line,
            ix + 26.0,
            y + 11.0,
            12.0,
            true,
            palette::FROST,
        );
        let hint = self.fonts.truncate_to_width(
            "Pair iPhone via Bluetooth and enable Share System Notifications in iPhone Settings.",
            11.0,
            false,
            iw - 24.0,
        );
        c.draw_text(
            &mut self.fonts,
            &hint,
            ix + 12.0,
            y + 32.0,
            11.0,
            false,
            palette::MIST,
        );

        let buttons = [
            (
                "Send Test Notification",
                HitAction::SendTestNotification,
                160.0,
            ),
            ("Solicit ANCS BLE", HitAction::SolicitBluezAncs, 134.0),
            ("Clear History", HitAction::ClearNotifications, 110.0),
        ];
        let mut bx = ix + 12.0;
        for (label, action, w) in buttons {
            let r = Rect::new(bx, y + 54.0, w, 26.0);
            let state = self.glass_state(Some(&action), quality, false);
            c.draw_liquid_glass(r, 13.0, GlassMaterial::Clear, state, Some(blur));
            c.draw_text_centered(
                &mut self.fonts,
                label,
                r.x + r.w * 0.5,
                r.y + 6.5,
                11.0,
                true,
                palette::FROST,
            );
            self.hit_regions.push(HitRegion { rect: r, action });
            bx += w + 8.0;
        }

        y += 106.0;
        let toggles = [
            (
                "Enable Notifications",
                self.settings.notifications.enabled,
                HitAction::ToggleNotificationsEnabled,
            ),
            (
                "Mute While Mirroring",
                self.settings.notifications.mute_while_mirroring,
                HitAction::ToggleMuteWhileMirroring,
            ),
            (
                "Hide Previews",
                self.settings.notifications.hide_previews,
                HitAction::ToggleHidePreviews,
            ),
        ];
        let chip_w = (iw - 16.0) / 3.0;
        for (i, (label, on, action)) in toggles.into_iter().enumerate() {
            let r = Rect::new(ix + i as f32 * (chip_w + 8.0), y, chip_w, 28.0);
            let state = self.glass_state(Some(&action), quality, false);
            let mat = if on {
                GlassMaterial::Prominent(palette::TIDE_BLUE)
            } else {
                GlassMaterial::Clear
            };
            c.draw_liquid_glass(r, 14.0, mat, state, Some(blur));
            c.draw_text_centered(
                &mut self.fonts,
                label,
                r.x + r.w * 0.5,
                r.y + 7.5,
                11.0,
                on,
                if on { palette::FROST } else { palette::MIST },
            );
            self.hit_regions.push(HitRegion { rect: r, action });
        }

        y += 42.0;
        if self.notification_history.is_empty() {
            c.draw_text_centered(
                &mut self.fonts,
                "No notifications yet — click 'Send Test Notification' to test FreeDesktop alerts.",
                panel.x + panel.w * 0.5,
                y + 70.0,
                12.0,
                false,
                palette::HAZE,
            );
            return;
        }

        for notif in self.notification_history.iter().take(5) {
            if y + 54.0 > panel.y + panel.h - pad {
                break;
            }
            let row = Rect::new(ix, y, iw, 50.0);
            c.fill_rounded_rect(row, 12.0, palette::CHROME_BODY.with_alpha(0.32));
            c.draw_directional_rim_only(row, 12.0, 8.0, 2.0, 0.35, 0.0);
            let headline = format!("{} • {}", notif.app_display_name, notif.title);
            let h_trunc = self
                .fonts
                .truncate_to_width(&headline, 12.0, true, iw - 24.0);
            c.draw_text(
                &mut self.fonts,
                &h_trunc,
                ix + 12.0,
                y + 9.0,
                12.0,
                true,
                palette::FROST,
            );
            let b_trunc = self
                .fonts
                .truncate_to_width(&notif.body, 11.2, false, iw - 24.0);
            c.draw_text(
                &mut self.fonts,
                &b_trunc,
                ix + 12.0,
                y + 27.0,
                11.2,
                false,
                palette::MIST,
            );
            y += 58.0;
        }
    }

    fn draw_primary_button(
        &mut self,
        c: &mut Canvas,
        cx: f32,
        y: f32,
        title: &str,
        quality: GlassQuality,
        blur: &crate::ui::glass::BlurBuffer,
    ) {
        let tw = self.fonts.measure_text(title, 14.0, true);
        let bw = (tw + 68.0).max(182.0);
        let bh = 44.0;
        let rect = Rect::new(cx - bw * 0.5, y, bw, bh);
        let tint = if self.backend_running {
            palette::EMBER_RED
        } else {
            palette::TIDE_BLUE
        };
        let state = self.glass_state(Some(&HitAction::PrimaryAction), quality, true);
        c.draw_liquid_glass(
            rect,
            22.0,
            GlassMaterial::Prominent(tint),
            state,
            Some(blur),
        );

        let content_w = 18.0 + tw;
        let start_x = cx - content_w * 0.5;
        if self.backend_running {
            c.draw_icon_stop(start_x + 6.0, rect.y + bh * 0.5, 5.5, palette::FROST);
        } else {
            c.draw_icon_play(start_x + 6.0, rect.y + bh * 0.5, 6.0, palette::FROST);
        }
        c.draw_text(
            &mut self.fonts,
            title,
            start_x + 19.0,
            rect.y + 13.0,
            14.0,
            true,
            palette::FROST,
        );
        self.hit_regions.push(HitRegion {
            rect,
            action: HitAction::PrimaryAction,
        });
    }

    fn draw_settings_modal(
        &mut self,
        c: &mut Canvas,
        lw: f32,
        lh: f32,
        quality: GlassQuality,
        blur: &crate::ui::glass::BlurBuffer,
    ) {
        c.fill_rounded_rect(
            Rect::new(0.0, 0.0, lw, lh),
            0.0,
            palette::CONTACT_SHADOW.with_alpha(0.45),
        );
        // Clear underlying hitboxes so clicks inside modal only interact with modal
        self.hit_regions.clear();

        let mw = 488.0_f32.min(lw - 40.0);
        let mh = 516.0_f32.min(lh - 20.0);
        let modal = Rect::new((lw - mw) * 0.5, (lh - mh) * 0.5, mw, mh);
        c.draw_liquid_glass(
            modal,
            24.0,
            GlassMaterial::Regular,
            GlassState::with_shadow(quality, false),
            Some(blur),
        );

        let pad = 24.0;
        let ix = modal.x + pad;
        let iw = modal.w - pad * 2.0;
        let mut y = modal.y + 18.0;

        c.draw_text(
            &mut self.fonts,
            "Settings",
            ix,
            y,
            16.5,
            true,
            palette::FROST,
        );
        let close_rect = Rect::new(ix + iw - 26.0, y - 2.0, 26.0, 26.0);
        let close_state = self.glass_state(Some(&HitAction::CloseSettings), quality, false);
        c.draw_liquid_glass(
            close_rect,
            13.0,
            GlassMaterial::Clear,
            close_state,
            Some(blur),
        );
        c.draw_icon_close(
            close_rect.x + 13.0,
            close_rect.y + 13.0,
            4.2,
            palette::FROST,
        );
        self.hit_regions.push(HitRegion {
            rect: close_rect,
            action: HitAction::CloseSettings,
        });

        y += 34.0;
        c.draw_text(
            &mut self.fonts,
            "Connection",
            ix,
            y,
            12.2,
            true,
            palette::MIST,
        );
        y += 20.0;

        let modes = [
            (TransportPreference::Auto, "Automatic"),
            (TransportPreference::Usb, "USB only"),
            (TransportPreference::Wifi, "Wi-Fi only"),
            (TransportPreference::Airplay, "AirPlay"),
        ];
        let seg_w = (iw - 12.0) / 4.0;
        for (i, (mode, label)) in modes.iter().enumerate() {
            let r = Rect::new(ix + i as f32 * (seg_w + 4.0), y, seg_w, 28.0);
            let sel = self.settings.transport == *mode;
            let action = HitAction::SettingsSelectTransport(*mode);
            let state = self.glass_state(Some(&action), quality, false);
            c.draw_liquid_glass(
                r,
                9.0,
                if sel {
                    GlassMaterial::Prominent(palette::TIDE_BLUE)
                } else {
                    GlassMaterial::Clear
                },
                state,
                Some(blur),
            );
            c.draw_text_centered(
                &mut self.fonts,
                label,
                r.x + r.w * 0.5,
                r.y + 7.5,
                11.2,
                sel,
                if sel { palette::FROST } else { palette::MIST },
            );
            self.hit_regions.push(HitRegion { rect: r, action });
        }

        y += 38.0;
        c.draw_text(
            &mut self.fonts,
            "Stream Bitrate (USB / Wi-Fi)",
            ix,
            y,
            11.8,
            true,
            palette::MIST,
        );
        y += 18.0;
        let bitrates = [
            (StreamBitratePreset::Auto, "Auto"),
            (StreamBitratePreset::High, "25 Mbps"),
            (StreamBitratePreset::Balanced, "12 Mbps"),
            (StreamBitratePreset::Saver, "6 Mbps"),
        ];
        for (i, (preset, label)) in bitrates.iter().enumerate() {
            let r = Rect::new(ix + i as f32 * (seg_w + 4.0), y, seg_w, 26.0);
            let sel = self.settings.stream_bitrate == *preset;
            let action = HitAction::SettingsSelectBitrate(*preset);
            let state = self.glass_state(Some(&action), quality, false);
            c.draw_liquid_glass(
                r,
                8.0,
                if sel {
                    GlassMaterial::Prominent(palette::TIDE_BLUE)
                } else {
                    GlassMaterial::Clear
                },
                state,
                Some(blur),
            );
            c.draw_text_centered(
                &mut self.fonts,
                label,
                r.x + r.w * 0.5,
                r.y + 6.5,
                10.8,
                sel,
                if sel { palette::FROST } else { palette::MIST },
            );
            self.hit_regions.push(HitRegion { rect: r, action });
        }

        y += 34.0;
        c.draw_text(
            &mut self.fonts,
            "AirPlay Resolution & FPS",
            ix,
            y,
            11.8,
            true,
            palette::MIST,
        );
        y += 18.0;
        let airplay_res = [
            (AirPlayResolution::R720p, "720p"),
            (AirPlayResolution::R1080p, "1080p"),
            (AirPlayResolution::R1440p, "1440p"),
            (AirPlayResolution::R2160p, "4K"),
        ];
        let res_seg_w = (iw - 16.0 - 58.0) / 4.0;
        for (i, (res, label)) in airplay_res.iter().enumerate() {
            let r = Rect::new(ix + i as f32 * (res_seg_w + 4.0), y, res_seg_w, 26.0);
            let sel = self.settings.airplay_resolution == *res;
            let action = HitAction::SettingsSelectAirplayRes(*res);
            let state = self.glass_state(Some(&action), quality, false);
            c.draw_liquid_glass(
                r,
                8.0,
                if sel {
                    GlassMaterial::Prominent(palette::TIDE_BLUE)
                } else {
                    GlassMaterial::Clear
                },
                state,
                Some(blur),
            );
            c.draw_text_centered(
                &mut self.fonts,
                label,
                r.x + r.w * 0.5,
                r.y + 6.5,
                10.8,
                sel,
                if sel { palette::FROST } else { palette::MIST },
            );
            self.hit_regions.push(HitRegion { rect: r, action });
        }
        let fps_rect = Rect::new(ix + iw - 54.0, y, 54.0, 26.0);
        let fps_state =
            self.glass_state(Some(&HitAction::SettingsToggleAirplayFps), quality, false);
        c.draw_liquid_glass(fps_rect, 8.0, GlassMaterial::Clear, fps_state, Some(blur));
        let fps_lbl = if self.settings.airplay_fps <= 30 {
            "30fps"
        } else {
            "60fps"
        };
        let fps_tw = self
            .fonts
            .measure_text_kind(fps_lbl, 10.6, FontFaceKind::Mono);
        c.draw_text_kind(
            &mut self.fonts,
            fps_lbl,
            fps_rect.x + (fps_rect.w - fps_tw) * 0.5,
            fps_rect.y + 6.5,
            10.6,
            FontFaceKind::Mono,
            palette::FROST,
        );
        self.hit_regions.push(HitRegion {
            rect: fps_rect,
            action: HitAction::SettingsToggleAirplayFps,
        });

        y += 36.0;
        let toggles = [
            (
                "Connect automatically when an iPhone appears",
                self.settings.auto_connect,
                HitAction::ToggleAutoConnect,
            ),
            (
                "Resize mirror window when orientation changes",
                self.settings.auto_rotate,
                HitAction::ToggleAutoRotate,
            ),
            (
                "Check for updates on launch",
                self.settings.auto_check_updates,
                HitAction::ToggleAutoCheckUpdates,
            ),
            (
                "Keep running in system tray when closed",
                self.settings.notifications.keep_in_menu_bar,
                HitAction::ToggleKeepInTray,
            ),
            (
                "Show mirror toolbar overlay",
                self.settings.show_mirror_toolbar,
                HitAction::ToggleShowMirrorToolbar,
            ),
        ];
        for (label, enabled, action) in toggles {
            let row = Rect::new(ix, y, iw, 26.0);
            let switch_rect = Rect::new(ix, y + 3.0, 36.0, 20.0);
            c.fill_rounded_rect(
                switch_rect,
                10.0,
                if enabled {
                    palette::TIDE_BLUE.with_alpha(0.75)
                } else {
                    palette::CHROME_BODY.with_alpha(0.65)
                },
            );
            c.draw_directional_rim_only(switch_rect, 10.0, 6.0, 2.0, 0.55, 0.0);
            let knob_cx = if enabled {
                switch_rect.x + switch_rect.w - 10.0
            } else {
                switch_rect.x + 10.0
            };
            c.fill_circle(knob_cx, switch_rect.y + 10.0, 7.2, palette::FROST);
            c.draw_text(
                &mut self.fonts,
                label,
                ix + 46.0,
                y + 5.0,
                11.8,
                false,
                palette::FROST,
            );
            self.hit_regions.push(HitRegion { rect: row, action });
            y += 28.0;
        }

        // Glass quality selector row
        y += 4.0;
        let quality_row = Rect::new(ix, y, iw, 28.0);
        c.draw_text(
            &mut self.fonts,
            "Glass quality",
            ix,
            y + 6.0,
            11.8,
            true,
            palette::MIST,
        );
        let quality_pill = Rect::new(ix + iw - 96.0, y + 1.0, 96.0, 26.0);
        let q_state = self.glass_state(Some(&HitAction::CycleGlassQuality), quality, false);
        c.draw_liquid_glass(
            quality_pill,
            13.0,
            GlassMaterial::Clear,
            q_state,
            Some(blur),
        );
        c.draw_text_centered(
            &mut self.fonts,
            self.settings.glass_quality.label(),
            quality_pill.x + quality_pill.w * 0.5,
            quality_pill.y + 6.5,
            11.2,
            true,
            palette::FROST,
        );
        self.hit_regions.push(HitRegion {
            rect: quality_row,
            action: HitAction::CycleGlassQuality,
        });

        y += 38.0;
        let check_btn = Rect::new(ix, y, 124.0, 30.0);
        let check_state = self.glass_state(Some(&HitAction::SettingsCheckUpdates), quality, false);
        c.draw_liquid_glass(
            check_btn,
            11.0,
            GlassMaterial::Clear,
            check_state,
            Some(blur),
        );
        c.draw_text_centered(
            &mut self.fonts,
            if self.is_checking_updates {
                "Checking…"
            } else {
                "Check Updates"
            },
            check_btn.x + check_btn.w * 0.5,
            check_btn.y + 8.0,
            11.3,
            true,
            if self.is_installing_update {
                palette::HAZE
            } else {
                palette::FROST
            },
        );
        if !self.is_checking_updates && !self.is_installing_update {
            self.hit_regions.push(HitRegion {
                rect: check_btn,
                action: HitAction::SettingsCheckUpdates,
            });
        }

        let mut msg_x = ix + 134.0;
        if let Some(update) = &self.available_update {
            let install_btn = Rect::new(msg_x, y, 86.0, 30.0);
            let inst_state = self.glass_state(Some(&HitAction::InstallUpdate), quality, false);
            c.draw_liquid_glass(
                install_btn,
                11.0,
                GlassMaterial::Prominent(palette::TIDE_BLUE),
                inst_state,
                Some(blur),
            );
            let lbl = if self.is_installing_update {
                "Updating…".to_string()
            } else {
                format!("Install {}", update.version)
            };
            let trunc_lbl = self.fonts.truncate_to_width(&lbl, 11.0, true, 78.0);
            c.draw_text_centered(
                &mut self.fonts,
                &trunc_lbl,
                install_btn.x + install_btn.w * 0.5,
                install_btn.y + 8.0,
                11.0,
                true,
                palette::FROST,
            );
            if !self.is_installing_update {
                self.hit_regions.push(HitRegion {
                    rect: install_btn,
                    action: HitAction::InstallUpdate,
                });
            }
            msg_x += 94.0;
        }

        let done_btn = Rect::new(ix + iw - 70.0, y, 70.0, 30.0);
        if let Some(msg) = &self.update_status_message {
            let avail_w = (done_btn.x - msg_x - 8.0).max(40.0);
            let trunc = self.fonts.truncate_to_width(msg, 10.8, false, avail_w);
            c.draw_text(
                &mut self.fonts,
                &trunc,
                msg_x,
                y + 8.5,
                10.8,
                false,
                palette::MIST,
            );
        }

        let done_state = self.glass_state(Some(&HitAction::CloseSettings), quality, false);
        c.draw_liquid_glass(
            done_btn,
            11.0,
            GlassMaterial::Prominent(palette::TIDE_BLUE),
            done_state,
            Some(blur),
        );
        c.draw_text_centered(
            &mut self.fonts,
            "Done",
            done_btn.x + done_btn.w * 0.5,
            done_btn.y + 8.0,
            11.8,
            true,
            palette::FROST,
        );
        self.hit_regions.push(HitRegion {
            rect: done_btn,
            action: HitAction::CloseSettings,
        });

        let ver = Self::app_version_label();
        let ver_tw = self.fonts.measure_text_kind(&ver, 10.4, FontFaceKind::Mono);
        c.draw_text_kind(
            &mut self.fonts,
            &ver,
            modal.x + (modal.w - ver_tw) * 0.5,
            modal.y + modal.h - 22.0,
            10.4,
            FontFaceKind::Mono,
            palette::HAZE,
        );
    }

    fn hit_test(&self, lx: f32, ly: f32) -> Option<HitAction> {
        self.hit_regions
            .iter()
            .rev()
            .find(|region| region.rect.contains(lx, ly))
            .map(|region| region.action.clone())
    }
}

impl ApplicationHandler<LauncherEvent> for LauncherApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        event_loop.set_control_flow(ControlFlow::Wait);
        if !self.background_started {
            self.background_started = true;
            if !self.create_launcher_window(event_loop) {
                event_loop.exit();
                return;
            }

            self.trigger_scan(false);
            if self.settings.auto_check_updates {
                self.trigger_update_check(true);
            }

            let scan_proxy = self.proxy.clone();
            tokio::spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_secs(4));
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                interval.tick().await;
                loop {
                    interval.tick().await;
                    if scan_proxy.send_event(LauncherEvent::ScanRequested).is_err() {
                        break;
                    }
                }
            });

            if self.settings.notifications.enabled {
                let ancs_proxy = self.proxy.clone();
                let (ancs_tx, mut ancs_rx) = tokio::sync::mpsc::unbounded_channel();
                spawn_bluez_ancs_loop(ancs_tx);
                tokio::spawn(async move {
                    while let Some(ev) = ancs_rx.recv().await {
                        if ancs_proxy.send_event(LauncherEvent::BluezAncs(ev)).is_err() {
                            break;
                        }
                    }
                });
            }

            let tray_proxy = self.proxy.clone();
            let (tray_tx, mut tray_rx) = tokio::sync::mpsc::unbounded_channel();
            self.tray_handle = Some(spawn_linux_tray(self.tray_menu_state(), tray_tx));
            tokio::spawn(async move {
                while let Some(ev) = tray_rx.recv().await {
                    if tray_proxy.send_event(LauncherEvent::Tray(ev)).is_err() {
                        break;
                    }
                }
            });

            self.sync_tray_state();
            self.render();
        } else if self.window.is_none()
            && !self.hidden_in_tray
            && self.create_launcher_window(event_loop)
        {
            self.sync_tray_state();
            self.render();
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: LauncherEvent) {
        match event {
            LauncherEvent::ScanRequested => self.trigger_scan(false),
            LauncherEvent::DevicesScanned { manual, result } => {
                let was_manual_scanning = self.is_manual_scanning;
                let prev_selected = self.selected_id.clone();
                let prev_error = self.error.clone();
                self.is_scanning = false;
                if manual {
                    self.is_manual_scanning = false;
                }
                let mut list_changed = false;
                match result {
                    Ok(mut scanned) => {
                        scanned.sort_by(|a, b| {
                            if a.is_usb() != b.is_usb() {
                                return (!a.is_usb()).cmp(&(!b.is_usb()));
                            }
                            a.udid.cmp(&b.udid)
                        });
                        if self.devices != scanned {
                            self.devices = scanned;
                            list_changed = true;
                        }
                        if !self.backend_running && !self.pairing_in_progress {
                            self.error = None;
                        }
                        self.sync_selection();
                        if self.settings.auto_connect
                            && !self.did_auto_connect
                            && !self.backend_running
                            && self.settings.transport != TransportPreference::Airplay
                            && self.selected_device().is_some()
                        {
                            self.did_auto_connect = true;
                            self.start_mirror_session();
                        }
                    }
                    Err(msg) => {
                        if !self.devices.is_empty() {
                            self.devices.clear();
                            list_changed = true;
                        }
                        if self.settings.transport != TransportPreference::Airplay {
                            self.error = Some(msg);
                        }
                    }
                }
                self.sync_tray_state();
                if manual
                    || was_manual_scanning != self.is_manual_scanning
                    || list_changed
                    || prev_selected != self.selected_id
                    || prev_error != self.error
                {
                    self.request_redraw();
                }
            }
            LauncherEvent::NearbyScanned(nearby) => {
                if self.nearby_devices != nearby {
                    self.nearby_devices = nearby;
                    self.request_redraw();
                }
            }
            LauncherEvent::UpdateChecked {
                silent,
                result,
                status,
            } => {
                self.is_checking_updates = false;
                match result {
                    Ok(Some(update)) => {
                        self.available_update = Some(update);
                        self.update_dismissed = false;
                        self.update_failed_open_fallback = false;
                        self.update_status_message = Some(status);
                    }
                    Ok(None) => {
                        self.available_update = None;
                        self.update_failed_open_fallback = false;
                        if !silent {
                            self.update_status_message = Some(status);
                        }
                    }
                    Err(msg) => {
                        if !silent {
                            self.update_status_message = Some(msg);
                        }
                    }
                }
                self.request_redraw();
            }
            LauncherEvent::UpdateInstallProgress(msg) => {
                self.update_status_message = Some(msg);
                self.request_redraw();
            }
            LauncherEvent::UpdateInstallFinished(res) => {
                self.is_installing_update = false;
                match res {
                    Ok(relaunch_path) => {
                        self.update_status_message = Some("Restarting…".to_string());
                        self.stop_mirror_session();
                        self.renderer = None;
                        self.window = None;
                        match spawn_detached_relaunch(&relaunch_path) {
                            Ok(()) => {
                                event_loop.exit();
                            }
                            Err(err) => {
                                self.error = Some(format!(
                                    "Update installed, but automatic restart failed: {err}. Please reopen iPhone Mirror."
                                ));
                                self.update_status_message =
                                    Some("Installed! Please restart manually.".to_string());
                            }
                        }
                    }
                    Err(err) => {
                        self.update_failed_open_fallback = true;
                        self.update_status_message = Some(err.clone());
                        self.error = Some(err);
                    }
                }
                self.request_redraw();
            }
            LauncherEvent::BackendExited {
                exit_ok,
                error_detail,
            } => {
                self.backend_running = false;
                self.backend_cancel = None;
                self.status_notice = None;
                if let Some(window) = &self.window {
                    window.focus_window();
                }
                if !exit_ok {
                    self.error = Some(error_detail.unwrap_or_else(|| {
                        "The mirror session ended. Keep the iPhone unlocked, trusted, and on the same network, then reconnect.".to_string()
                    }));
                    if self.window.is_none() {
                        self.show_window(event_loop);
                    }
                }
                self.sync_tray_state();
                self.request_redraw();
            }
            LauncherEvent::PairFinished(res) => {
                self.pairing_in_progress = false;
                match res {
                    Ok(msg) => {
                        self.status_notice = Some(msg);
                        self.error = None;
                        self.trigger_scan(false);
                    }
                    Err(err) => {
                        self.status_notice = None;
                        self.error = Some(err);
                    }
                }
                self.request_redraw();
            }
            LauncherEvent::BluezStatusUpdated(detail) => {
                if !self.bluez_status.starts_with("ANCS active:") {
                    self.bluez_status = detail;
                    self.sync_tray_state();
                    self.request_redraw();
                }
            }
            LauncherEvent::BluezAncs(ev) => {
                let now = std::time::Instant::now();
                match ev {
                    BluezAncsEvent::Status(msg) => {
                        self.bluez_status = msg;
                    }
                    BluezAncsEvent::Connected { device_name } => {
                        self.bluez_status = format!("ANCS active: {device_name}");
                        if let Some(engine) = &mut self.notification_engine {
                            let _ = engine.handle_host_message(
                                HostToDaemonMessage::BleConnected {
                                    peripheral_name: device_name,
                                },
                                now,
                            );
                        }
                        self.sync_tray_state();
                    }
                    BluezAncsEvent::Disconnected { reason } => {
                        self.bluez_cp_tx = None;
                        self.bluez_status = format!("ANCS disconnected ({reason})");
                        if let Some(engine) = &mut self.notification_engine {
                            let _ = engine.handle_host_message(
                                HostToDaemonMessage::BleDisconnected { reason },
                                now,
                            );
                        }
                        self.sync_tray_state();
                    }
                    BluezAncsEvent::CommandChannelReady(tx) => {
                        self.bluez_cp_tx = Some(tx);
                    }
                    BluezAncsEvent::NotificationSourcePacket(raw) => {
                        if let Some(engine) = &mut self.notification_engine {
                            let outs = engine.handle_notification_source(&raw, now);
                            self.process_daemon_outputs(outs);
                        }
                    }
                    BluezAncsEvent::DataSourcePacket(raw) => {
                        if let Some(engine) = &mut self.notification_engine {
                            let outs = engine.handle_data_source(&raw, now);
                            self.process_daemon_outputs(outs);
                        }
                    }
                }
                self.request_redraw();
            }
            LauncherEvent::Tray(ev) => match ev {
                TrayEvent::WatcherReady(ready) => {
                    self.tray_watcher_ready = ready;
                    self.sync_tray_state();
                }
                TrayEvent::Command(cmd) => match cmd {
                    TrayCommand::ToggleWindow => {
                        if self.window.is_some() {
                            self.hide_to_tray();
                        } else {
                            self.show_window(event_loop);
                        }
                    }
                    TrayCommand::ShowWindow => {
                        self.show_window(event_loop);
                    }
                    TrayCommand::ToggleMirroring => {
                        if self.backend_running {
                            self.stop_mirror_session();
                            self.sync_tray_state();
                        } else if self.settings.transport == TransportPreference::Airplay
                            || self.selected_device().is_some()
                        {
                            self.start_mirror_session();
                            self.sync_tray_state();
                        } else {
                            self.show_window(event_loop);
                        }
                    }
                    TrayCommand::TogglePauseNotifications => {
                        self.notifications_paused = !self.notifications_paused;
                        self.sync_tray_state();
                        self.request_redraw();
                    }
                    TrayCommand::SendTestNotification => {
                        self.send_test_notification();
                    }
                    TrayCommand::ToggleKeepInTray => {
                        self.settings.notifications.keep_in_menu_bar =
                            !self.settings.notifications.keep_in_menu_bar;
                        self.sync_notification_settings();
                        self.request_redraw();
                    }
                    TrayCommand::OpenNotificationBundle(bundle_id) => {
                        self.open_bundle_from_tray(event_loop, bundle_id);
                    }
                    TrayCommand::Quit => {
                        self.stop_mirror_session();
                        self.renderer = None;
                        self.window = None;
                        event_loop.exit();
                    }
                },
            },
            LauncherEvent::StreamActive => {
                if self.backend_running {
                    self.status_notice = Some("Mirror session active".to_string());
                    self.sync_tray_state();
                    self.request_redraw();
                }
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => {
                if self.settings.notifications.keep_in_menu_bar && self.tray_watcher_ready {
                    self.hide_to_tray();
                } else {
                    self.stop_mirror_session();
                    self.renderer = None;
                    self.window = None;
                    event_loop.exit();
                }
            }
            WindowEvent::Resized(size) => {
                if let Some(renderer) = &self.renderer {
                    renderer.resize(size.width, size.height);
                }
                self.request_redraw();
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                self.request_redraw();
            }
            WindowEvent::RedrawRequested => {
                self.render();
            }
            WindowEvent::CursorMoved { position, .. } => {
                if let Some(window) = &self.window {
                    let logical: LogicalPosition<f32> = position.to_logical(window.scale_factor());
                    self.cursor_logical = Some((logical.x, logical.y));
                    let next_hover = self.hit_test(logical.x, logical.y);
                    if next_hover != self.hovered_action {
                        window.set_cursor(if next_hover.is_some() {
                            CursorIcon::Pointer
                        } else {
                            CursorIcon::Default
                        });
                        self.hovered_action = next_hover;
                        self.request_redraw();
                    }
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                if let Some((lx, ly)) = self.cursor_logical {
                    if let Some(action) = self.hit_test(lx, ly) {
                        self.press_held = true;
                        self.pressed_action = Some(action.clone());
                        self.last_anim_tick = Instant::now();
                        self.handle_action(action);
                    } else if self.show_settings {
                        self.show_settings = false;
                        self.request_redraw();
                    }
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Left,
                ..
            } => {
                if self.press_held {
                    self.press_held = false;
                    let now = Instant::now();
                    self.last_anim_tick = now;
                    self.next_anim_frame = Some(now + Duration::from_millis(16));
                    self.request_redraw();
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let dy = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y * 24.0,
                    MouseScrollDelta::PixelDelta(pos) => pos.y as f32,
                };
                if (self.cursor_logical.map(|(x, _)| x).unwrap_or(0.0)) < SIDEBAR_WIDTH + OUTER_PAD
                {
                    self.device_scroll = (self.device_scroll - dy).max(0.0);
                    self.request_redraw();
                }
            }
            WindowEvent::ModifiersChanged(mods) => {
                self.modifiers = mods.state();
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                match &event.logical_key {
                    Key::Named(NamedKey::Escape) if self.show_settings => {
                        self.show_settings = false;
                        self.request_redraw();
                    }
                    Key::Named(NamedKey::Enter) if !self.show_settings => {
                        self.handle_action(HitAction::PrimaryAction);
                    }
                    Key::Character(ch)
                        if self.modifiers.control_key() && ch.eq_ignore_ascii_case("r") =>
                    {
                        self.trigger_scan(true);
                    }
                    Key::Character(ch) if self.modifiers.control_key() && ch.as_str() == "," => {
                        self.show_settings = !self.show_settings;
                        self.request_redraw();
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(target_at) = self.next_anim_frame {
            let now = Instant::now();
            if now >= target_at {
                if self.step_animations(now) {
                    self.request_redraw();
                }
                if self.is_animating() {
                    let next = now + Duration::from_millis(16);
                    self.next_anim_frame = Some(next);
                    event_loop.set_control_flow(ControlFlow::WaitUntil(next));
                } else {
                    self.next_anim_frame = None;
                    event_loop.set_control_flow(ControlFlow::Wait);
                }
            } else {
                event_loop.set_control_flow(ControlFlow::WaitUntil(target_at));
            }
        } else if self.is_animating() {
            let next = Instant::now() + Duration::from_millis(16);
            self.next_anim_frame = Some(next);
            event_loop.set_control_flow(ControlFlow::WaitUntil(next));
        } else {
            event_loop.set_control_flow(ControlFlow::Wait);
        }
    }
}

pub fn run_launcher() -> Result<()> {
    let event_loop = EventLoop::<LauncherEvent>::with_user_event()
        .build()
        .context("Failed to create launcher event loop")?;
    let proxy = event_loop.create_proxy();
    let mut app = LauncherApp::new(proxy);
    event_loop
        .run_app(&mut app)
        .context("Launcher event loop failed")?;
    Ok(())
}

async fn scan_devices_json() -> Result<Vec<LauncherDevice>, String> {
    let exe = env::current_exe().map_err(|e| format!("Failed to find executable: {e}"))?;
    let output = tokio::process::Command::new(exe)
        .args(["devices", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .map_err(|e| format!("Couldn't scan for iPhones: {e}"))?;
    if !output.status.success() {
        return Err(
            "Couldn't scan for iPhones. Check that usbmuxd / Apple Mobile Device services are running."
                .to_string(),
        );
    }
    serde_json::from_slice::<Vec<LauncherDevice>>(&output.stdout)
        .map_err(|e| format!("Invalid device list JSON: {e}"))
}

async fn scan_nearby_avahi() -> Vec<NearbyDevice> {
    let mut found = Vec::new();
    for service in ["_remotepairing._tcp", "_apple-mobdev2._tcp"] {
        let Ok(Ok(output)) = tokio::time::timeout(
            Duration::from_millis(900),
            tokio::process::Command::new("avahi-browse")
                .args(["-pt", service])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .output(),
        )
        .await
        else {
            continue;
        };
        if !output.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let mut names = BTreeSet::new();
        for line in text.lines() {
            let fields: Vec<&str> = line.split(';').collect();
            if fields.len() >= 4 && (fields[0] == "+" || fields[0] == "=") {
                let name = fields[3].trim();
                if !name.is_empty() {
                    names.insert(name.to_string());
                }
            }
        }
        for name in names {
            found.push(NearbyDevice {
                name,
                service: service.to_string(),
            });
        }
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

async fn run_pair_subcommand(udid: &str) -> Result<String, String> {
    let exe = env::current_exe().map_err(|e| format!("Failed to find executable: {e}"))?;
    let output = tokio::process::Command::new(exe)
        .args(["pair", "--udid", udid])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .map_err(|e| format!("Failed to run pairing command: {e}"))?;
    if output.status.success() {
        Ok("Paired! Wi-Fi mirroring is now available.".to_string())
    } else {
        let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let out = String::from_utf8_lossy(&output.stdout).trim().to_string();
        Err(if !err.is_empty() {
            err
        } else if !out.is_empty() {
            out
        } else {
            "Wi-Fi pairing failed. Unlock your iPhone and accept Trust.".to_string()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::updater::is_newer_version;

    fn sample_device(
        udid: &str,
        conn: &str,
        name: Option<&str>,
        model: Option<&str>,
    ) -> LauncherDevice {
        LauncherDevice {
            udid: udid.to_string(),
            connection_type: conn.to_string(),
            device_id: 1,
            host: None,
            port: None,
            name: name.map(str::to_string),
            model: model.map(str::to_string),
            platform: None,
        }
    }

    #[test]
    fn semver_comparison_handles_upgrades_and_betas() {
        assert!(is_newer_version("v0.5.0", "0.4.0", false));
        assert!(!is_newer_version("v0.4.0", "0.4.0", false));
        assert!(!is_newer_version("v0.3.9", "0.4.0", false));
        assert!(is_newer_version("v0.4.0", "0.4.0", true));
        assert!(!is_newer_version("v0.4.0-beta.2", "0.4.0", true));
    }

    #[test]
    fn auto_transport_deduplicates_by_udid_and_prefers_usb() {
        let devices = vec![
            sample_device(
                "00008110-AAA",
                "usb",
                Some("Arifian's iPhone"),
                Some("iPhone 15"),
            ),
            sample_device(
                "00008110-AAA",
                "network",
                Some("Arifian's iPhone"),
                Some("iPhone 15"),
            ),
            sample_device("00008110-BBB", "network", Some("Second iPhone"), None),
        ];
        let auto = filter_devices_for_transport(&devices, TransportPreference::Auto);
        assert_eq!(auto.len(), 2);
        assert!(auto[0].is_usb());
        assert_eq!(auto[1].udid, "00008110-BBB");

        let wifi_only = filter_devices_for_transport(&devices, TransportPreference::Wifi);
        assert_eq!(wifi_only.len(), 2);
        assert!(wifi_only.iter().all(LauncherDevice::is_network));
    }

    #[test]
    fn display_name_formats_user_and_model_and_skips_uuid() {
        let named = sample_device("123", "usb", Some("Arifian"), Some("iPhone SE"));
        assert_eq!(named.display_name(), "Arifian · iPhone SE");

        let uuid_name = sample_device(
            "123",
            "network",
            Some("00008110-001A2B3C4D5E6F70"),
            Some("iPhone 16"),
        );
        assert_eq!(uuid_name.display_name(), "iPhone (Wi-Fi) · iPhone 16");
    }
}
