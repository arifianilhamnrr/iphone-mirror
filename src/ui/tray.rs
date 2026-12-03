// language: Rust, file: src/ui/tray.rs
//! System tray / menu bar manager.
//!
//! macOS uses the native SwiftUI `MenuBarController` (`NSStatusBar`).
//! Linux implements `org.kde.StatusNotifierItem` + `com.canonical.dbusmenu` over
//! session D-Bus (`zbus`) so the app stays available in Waybar, KDE Plasma,
//! GNOME (AppIndicator), XFCE, and X11 trays when the main window is closed.

use tracing::info;

pub struct TrayManager {
    pub is_active: bool,
}

impl TrayManager {
    pub fn new() -> Self {
        Self { is_active: false }
    }

    /// Initializes platform tray integration placeholder when running standalone.
    pub fn init_status_item(&mut self) {
        #[cfg(target_os = "macos")]
        {
            info!("Registering NSStatusItem on macOS Menu Bar (Tahoe/Sequoia)...");
            self.is_active = true;
        }

        #[cfg(not(target_os = "macos"))]
        {
            info!("Tray manager initialized (D-Bus StatusNotifierItem active in launcher mode)");
            self.is_active = true;
        }
    }
}

impl Default for TrayManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(not(target_os = "macos"))]
mod linux_tray {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Arc, RwLock};
    use tokio::sync::mpsc;
    use tracing::{debug, warn};
    use zbus::export::futures_util::StreamExt;
    use zbus::fdo::DBusProxy;
    use zbus::object_server::SignalContext;
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
    use zbus::{interface, Connection};

    const SNI_OBJECT_PATH: &str = "/StatusNotifierItem";
    const MENU_OBJECT_PATH: &str = "/MenuBar";
    const WATCHER_SERVICE: &str = "org.kde.StatusNotifierWatcher";
    const WATCHER_PATH: &str = "/StatusNotifierWatcher";

    const ITEM_ID_STATUS: i32 = 1;
    const ITEM_ID_SEP1: i32 = 2;
    const ITEM_ID_TOGGLE_WINDOW: i32 = 3;
    const ITEM_ID_TOGGLE_MIRROR: i32 = 4;
    const ITEM_ID_SEP2: i32 = 5;
    const ITEM_ID_PAUSE_NOTIFS: i32 = 6;
    const ITEM_ID_TEST_NOTIF: i32 = 7;
    const ITEM_ID_SEP3: i32 = 8;
    const ITEM_ID_KEEP_IN_TRAY: i32 = 9;
    const ITEM_ID_SEP4: i32 = 10;
    const ITEM_ID_QUIT: i32 = 11;
    const ITEM_ID_RECENT_HEADER: i32 = 12;
    const ITEM_ID_RECENT_BASE: i32 = 100;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct TrayNotificationSummary {
        pub uid: u32,
        pub headline: String,
        pub bundle_id: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct TrayMenuState {
        pub window_visible: bool,
        pub backend_running: bool,
        pub can_start: bool,
        pub notifications_paused: bool,
        pub keep_in_tray: bool,
        pub status_summary: String,
        pub unread_count: usize,
        pub recent_notifications: Vec<TrayNotificationSummary>,
    }

    impl Default for TrayMenuState {
        fn default() -> Self {
            Self {
                window_visible: true,
                backend_running: false,
                can_start: false,
                notifications_paused: false,
                keep_in_tray: true,
                status_summary: "Discovery active".to_string(),
                unread_count: 0,
                recent_notifications: Vec::new(),
            }
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum TrayCommand {
        ToggleWindow,
        ShowWindow,
        ToggleMirroring,
        TogglePauseNotifications,
        SendTestNotification,
        ToggleKeepInTray,
        OpenNotificationBundle(String),
        Quit,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum TrayEvent {
        WatcherReady(bool),
        Command(TrayCommand),
    }

    #[derive(Clone)]
    pub struct LinuxTrayHandle {
        tx: mpsc::UnboundedSender<TrayMenuState>,
    }

    impl LinuxTrayHandle {
        pub fn update(&self, state: TrayMenuState) {
            let _ = self.tx.send(state);
        }
    }

    #[derive(Debug)]
    struct MenuNode {
        id: i32,
        props: HashMap<String, OwnedValue>,
        children: Vec<MenuNode>,
    }

    struct SharedTrayData {
        state: TrayMenuState,
        revision: u32,
        icon_theme_path: String,
    }

    impl SharedTrayData {
        fn build_menu(&self) -> (MenuNode, HashMap<i32, TrayCommand>) {
            let mut commands = HashMap::new();
            let mut children = Vec::new();

            children.push(MenuNode {
                id: ITEM_ID_STATUS,
                props: props_map(&[
                    (
                        "label",
                        val_str(&format!("iPhone Mirror · {}", self.state.status_summary)),
                    ),
                    ("enabled", val_bool(false)),
                ]),
                children: Vec::new(),
            });
            children.push(separator_node(ITEM_ID_SEP1));

            let win_label = if self.state.window_visible {
                "Hide iPhone Mirror"
            } else {
                "Open iPhone Mirror"
            };
            commands.insert(ITEM_ID_TOGGLE_WINDOW, TrayCommand::ToggleWindow);
            children.push(MenuNode {
                id: ITEM_ID_TOGGLE_WINDOW,
                props: props_map(&[("label", val_str(win_label)), ("enabled", val_bool(true))]),
                children: Vec::new(),
            });

            let mirror_label = if self.state.backend_running {
                "Stop Mirroring"
            } else {
                "Start Mirroring"
            };
            commands.insert(ITEM_ID_TOGGLE_MIRROR, TrayCommand::ToggleMirroring);
            children.push(MenuNode {
                id: ITEM_ID_TOGGLE_MIRROR,
                props: props_map(&[
                    ("label", val_str(mirror_label)),
                    (
                        "enabled",
                        val_bool(self.state.backend_running || self.state.can_start),
                    ),
                ]),
                children: Vec::new(),
            });

            children.push(separator_node(ITEM_ID_SEP2));

            commands.insert(ITEM_ID_PAUSE_NOTIFS, TrayCommand::TogglePauseNotifications);
            children.push(MenuNode {
                id: ITEM_ID_PAUSE_NOTIFS,
                props: props_map(&[
                    ("label", val_str("Pause iPhone Notifications")),
                    ("toggle-type", val_str("checkmark")),
                    (
                        "toggle-state",
                        val_i32(i32::from(self.state.notifications_paused)),
                    ),
                    ("enabled", val_bool(true)),
                ]),
                children: Vec::new(),
            });

            commands.insert(ITEM_ID_TEST_NOTIF, TrayCommand::SendTestNotification);
            children.push(MenuNode {
                id: ITEM_ID_TEST_NOTIF,
                props: props_map(&[
                    ("label", val_str("Send Test Notification")),
                    ("enabled", val_bool(true)),
                ]),
                children: Vec::new(),
            });

            if !self.state.recent_notifications.is_empty() {
                children.push(separator_node(ITEM_ID_SEP3));
                children.push(MenuNode {
                    id: ITEM_ID_RECENT_HEADER,
                    props: props_map(&[
                        ("label", val_str("Recent iPhone Notifications")),
                        ("enabled", val_bool(false)),
                    ]),
                    children: Vec::new(),
                });
                for (idx, item) in self.state.recent_notifications.iter().take(5).enumerate() {
                    let id = ITEM_ID_RECENT_BASE + idx as i32;
                    let cmd = if item.bundle_id.is_empty() {
                        TrayCommand::ShowWindow
                    } else {
                        TrayCommand::OpenNotificationBundle(item.bundle_id.clone())
                    };
                    commands.insert(id, cmd);
                    children.push(MenuNode {
                        id,
                        props: props_map(&[
                            ("label", val_str(&item.headline)),
                            ("enabled", val_bool(true)),
                        ]),
                        children: Vec::new(),
                    });
                }
            }

            children.push(separator_node(ITEM_ID_SEP4));

            commands.insert(ITEM_ID_KEEP_IN_TRAY, TrayCommand::ToggleKeepInTray);
            children.push(MenuNode {
                id: ITEM_ID_KEEP_IN_TRAY,
                props: props_map(&[
                    ("label", val_str("Keep Running in Tray When Closed")),
                    ("toggle-type", val_str("checkmark")),
                    ("toggle-state", val_i32(i32::from(self.state.keep_in_tray))),
                    ("enabled", val_bool(true)),
                ]),
                children: Vec::new(),
            });

            commands.insert(ITEM_ID_QUIT, TrayCommand::Quit);
            children.push(MenuNode {
                id: ITEM_ID_QUIT,
                props: props_map(&[
                    ("label", val_str("Quit iPhone Mirror")),
                    ("enabled", val_bool(true)),
                ]),
                children: Vec::new(),
            });

            let root = MenuNode {
                id: 0,
                props: props_map(&[("children-display", val_str("submenu"))]),
                children,
            };
            (root, commands)
        }
    }

    fn val_str(s: &str) -> OwnedValue {
        OwnedValue::try_from(Value::from(s.to_string())).expect("string value")
    }

    fn val_bool(b: bool) -> OwnedValue {
        OwnedValue::from(b)
    }

    fn val_i32(n: i32) -> OwnedValue {
        OwnedValue::from(n)
    }

    fn props_map(pairs: &[(&str, OwnedValue)]) -> HashMap<String, OwnedValue> {
        let mut map = HashMap::with_capacity(pairs.len());
        for (k, v) in pairs {
            if let Ok(cloned) = v.try_clone() {
                map.insert((*k).to_string(), cloned);
            }
        }
        map
    }

    fn separator_node(id: i32) -> MenuNode {
        MenuNode {
            id,
            props: props_map(&[("type", val_str("separator"))]),
            children: Vec::new(),
        }
    }

    fn filter_props(
        props: &HashMap<String, OwnedValue>,
        names: &[String],
    ) -> HashMap<String, OwnedValue> {
        let mut out = HashMap::new();
        for (k, v) in props {
            if names.is_empty() || names.iter().any(|n| n == k) {
                if let Ok(cloned) = v.try_clone() {
                    out.insert(k.clone(), cloned);
                }
            }
        }
        out
    }

    fn find_node(node: &MenuNode, id: i32) -> Option<&MenuNode> {
        if node.id == id {
            return Some(node);
        }
        for child in &node.children {
            if let Some(found) = find_node(child, id) {
                return Some(found);
            }
        }
        None
    }

    type DbusLayoutNode = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);
    type IconPixmap = (i32, i32, Vec<u8>);
    type SniToolTip = (String, Vec<IconPixmap>, String, String);

    fn serialize_menu_node(
        node: &MenuNode,
        recursion_depth: i32,
        property_names: &[String],
    ) -> DbusLayoutNode {
        let props = filter_props(&node.props, property_names);
        let children = if recursion_depth == 0 {
            Vec::new()
        } else {
            let next_depth = if recursion_depth < 0 {
                -1
            } else {
                recursion_depth - 1
            };
            node.children
                .iter()
                .filter_map(|child| {
                    let tuple = serialize_menu_node(child, next_depth, property_names);
                    OwnedValue::try_from(Value::from(tuple)).ok()
                })
                .collect()
        };
        (node.id, props, children)
    }

    /// Rasterizes a crisp ARGB32 (network-endian) icon matching iPhone Mirror branding.
    pub(super) fn render_tray_icon_argb32(
        size: i32,
        mirroring_active: bool,
        unread_count: usize,
    ) -> (i32, i32, Vec<u8>) {
        let s = size.max(16) as usize;
        let mut bytes = vec![0u8; s * s * 4];
        let sf = s as f32;
        let pad = sf * 0.06;
        let half = sf * 0.5 - pad;
        let radius = sf * 0.22;
        let cx = sf * 0.5;
        let cy = sf * 0.5;

        let phone_hw = sf * 0.21;
        let phone_hh = sf * 0.34;
        let phone_r = sf * 0.06;
        let badge_cx = sf * 0.78;
        let badge_cy = sf * 0.22;
        let badge_r = sf * 0.14;

        for y in 0..s {
            for x in 0..s {
                let px = x as f32 + 0.5;
                let py = y as f32 + 0.5;
                let bg_dist = rounded_box_sdf(px - cx, py - cy, half - radius, radius);
                let bg_alpha = (0.7 - bg_dist).clamp(0.0, 1.0);
                if bg_alpha <= 0.001 {
                    continue;
                }

                let t = ((px + py) / (2.0 * sf)).clamp(0.0, 1.0);
                let mut r = 42.0 + (22.0 - 42.0) * t;
                let mut g = 132.0 + (78.0 - 132.0) * t;
                let mut b = 250.0 + (225.0 - 250.0) * t;

                let p_outer = rounded_box_sdf(px - cx, py - cy, phone_hw - phone_r, phone_r);
                let p_inner = rounded_box_sdf(
                    px - cx,
                    py - cy,
                    (phone_hw - phone_r - sf * 0.055).max(0.1),
                    (phone_r - sf * 0.025).max(0.05),
                );
                let frame_cov =
                    ((0.5 - p_outer).clamp(0.0, 1.0) - (0.5 - p_inner).clamp(0.0, 1.0)).max(0.0);
                let notch_dist =
                    rounded_box_sdf(px - cx, py - (cy - phone_hh * 0.62), sf * 0.05, sf * 0.015);
                let notch_cov = (0.5 - notch_dist).clamp(0.0, 1.0);
                let white_cov = frame_cov.max(notch_cov);

                r = r * (1.0 - white_cov) + 252.0 * white_cov;
                g = g * (1.0 - white_cov) + 253.0 * white_cov;
                b = b * (1.0 - white_cov) + 255.0 * white_cov;

                let mut a = bg_alpha * 255.0;
                if mirroring_active || unread_count > 0 {
                    let bd = ((px - badge_cx).hypot(py - badge_cy)) - badge_r;
                    let bcov = (0.7 - bd).clamp(0.0, 1.0);
                    if bcov > 0.01 {
                        let (br, bgc, bb) = if mirroring_active {
                            (58.0, 224.0, 118.0)
                        } else {
                            (255.0, 82.0, 82.0)
                        };
                        r = r * (1.0 - bcov) + br * bcov;
                        g = g * (1.0 - bcov) + bgc * bcov;
                        b = b * (1.0 - bcov) + bb * bcov;
                        a = a.max(bcov * 255.0);
                    }
                }

                let idx = (y * s + x) * 4;
                let a_u8 = a.round().clamp(0.0, 255.0) as u8;
                // SNI IconPixmap uses premultiplied network-byte-order ARGB32.
                let premul = a_u8 as f32 / 255.0;
                bytes[idx] = a_u8;
                bytes[idx + 1] = (r * premul).round().clamp(0.0, 255.0) as u8;
                bytes[idx + 2] = (g * premul).round().clamp(0.0, 255.0) as u8;
                bytes[idx + 3] = (b * premul).round().clamp(0.0, 255.0) as u8;
            }
        }
        (s as i32, s as i32, bytes)
    }

    fn rounded_box_sdf(x: f32, y: f32, half_extent: f32, radius: f32) -> f32 {
        let qx = x.abs() - half_extent;
        let qy = y.abs() - half_extent;
        qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius
    }

    fn detect_icon_theme_dir() -> String {
        let xdg_data = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
        if let Some(dir) = xdg_data {
            let icons_root = dir.join("icons");
            if icons_root
                .join("hicolor/512x512/apps/iphone-mirror.png")
                .is_file()
            {
                return icons_root.to_string_lossy().into_owned();
            }
        }
        String::new()
    }

    struct StatusNotifierItemService {
        shared: Arc<RwLock<SharedTrayData>>,
        event_tx: mpsc::UnboundedSender<TrayEvent>,
    }

    #[interface(name = "org.kde.StatusNotifierItem")]
    impl StatusNotifierItemService {
        #[zbus(property)]
        fn category(&self) -> String {
            "ApplicationStatus".to_string()
        }

        #[zbus(property)]
        fn id(&self) -> String {
            "iphone-mirror".to_string()
        }

        #[zbus(property)]
        fn title(&self) -> String {
            "iPhone Mirror".to_string()
        }

        #[zbus(property)]
        fn status(&self) -> String {
            "Active".to_string()
        }

        #[zbus(property)]
        fn window_id(&self) -> u32 {
            0
        }

        #[zbus(property)]
        fn icon_name(&self) -> String {
            let guard = self.shared.read().expect("tray lock");
            if guard.icon_theme_path.is_empty() {
                String::new()
            } else {
                "iphone-mirror".to_string()
            }
        }

        #[zbus(property)]
        fn icon_theme_path(&self) -> String {
            self.shared
                .read()
                .expect("tray lock")
                .icon_theme_path
                .clone()
        }

        #[zbus(property)]
        fn icon_pixmap(&self) -> Vec<IconPixmap> {
            let guard = self.shared.read().expect("tray lock");
            vec![
                render_tray_icon_argb32(32, guard.state.backend_running, guard.state.unread_count),
                render_tray_icon_argb32(64, guard.state.backend_running, guard.state.unread_count),
            ]
        }

        #[zbus(property)]
        fn menu(&self) -> OwnedObjectPath {
            OwnedObjectPath::try_from(MENU_OBJECT_PATH).expect("valid menu object path")
        }

        #[zbus(property)]
        fn item_is_menu(&self) -> bool {
            false
        }

        #[zbus(property)]
        fn tool_tip(&self) -> SniToolTip {
            let guard = self.shared.read().expect("tray lock");
            (
                "iphone-mirror".to_string(),
                vec![render_tray_icon_argb32(
                    32,
                    guard.state.backend_running,
                    guard.state.unread_count,
                )],
                "iPhone Mirror".to_string(),
                guard.state.status_summary.clone(),
            )
        }

        fn activate(&self, _x: i32, _y: i32) {
            let _ = self
                .event_tx
                .send(TrayEvent::Command(TrayCommand::ToggleWindow));
        }

        fn secondary_activate(&self, _x: i32, _y: i32) {
            let _ = self
                .event_tx
                .send(TrayEvent::Command(TrayCommand::TogglePauseNotifications));
        }

        fn context_menu(&self, _x: i32, _y: i32) {}

        fn scroll(&self, _delta: i32, _orientation: &str) {}

        #[zbus(signal)]
        async fn new_icon(ctxt: &SignalContext<'_>) -> zbus::Result<()>;

        #[zbus(signal)]
        async fn new_tool_tip(ctxt: &SignalContext<'_>) -> zbus::Result<()>;
    }

    struct DbusMenuService {
        shared: Arc<RwLock<SharedTrayData>>,
        event_tx: mpsc::UnboundedSender<TrayEvent>,
    }

    #[interface(name = "com.canonical.dbusmenu")]
    impl DbusMenuService {
        #[zbus(property)]
        fn version(&self) -> u32 {
            3
        }

        #[zbus(property)]
        fn text_direction(&self) -> String {
            "ltr".to_string()
        }

        #[zbus(property)]
        fn status(&self) -> String {
            "normal".to_string()
        }

        #[zbus(property)]
        fn icon_theme_path(&self) -> Vec<String> {
            Vec::new()
        }

        fn get_layout(
            &self,
            parent_id: i32,
            recursion_depth: i32,
            property_names: Vec<String>,
        ) -> zbus::fdo::Result<(u32, DbusLayoutNode)> {
            let guard = self.shared.read().expect("tray lock");
            let (root, _) = guard.build_menu();
            let target = find_node(&root, parent_id).ok_or_else(|| {
                zbus::fdo::Error::InvalidArgs(format!("Unknown menu item id: {parent_id}"))
            })?;
            Ok((
                guard.revision,
                serialize_menu_node(target, recursion_depth, &property_names),
            ))
        }

        fn get_group_properties(
            &self,
            ids: Vec<i32>,
            property_names: Vec<String>,
        ) -> zbus::fdo::Result<Vec<(i32, HashMap<String, OwnedValue>)>> {
            let guard = self.shared.read().expect("tray lock");
            let (root, _) = guard.build_menu();
            let mut out = Vec::new();
            for id in ids {
                if let Some(node) = find_node(&root, id) {
                    out.push((id, filter_props(&node.props, &property_names)));
                }
            }
            Ok(out)
        }

        fn get_property(&self, id: i32, name: &str) -> zbus::fdo::Result<OwnedValue> {
            let guard = self.shared.read().expect("tray lock");
            let (root, _) = guard.build_menu();
            let node = find_node(&root, id).ok_or_else(|| {
                zbus::fdo::Error::InvalidArgs(format!("Unknown menu item id: {id}"))
            })?;
            let val = node.props.get(name).ok_or_else(|| {
                zbus::fdo::Error::InvalidArgs(format!("Property {name} missing on id {id}"))
            })?;
            val.try_clone()
                .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
        }

        fn event(&self, id: i32, event_id: &str, _data: OwnedValue, _timestamp: u32) {
            if event_id == "clicked" {
                let cmd = {
                    let guard = self.shared.read().expect("tray lock");
                    let (_, map) = guard.build_menu();
                    map.get(&id).cloned()
                };
                if let Some(c) = cmd {
                    let _ = self.event_tx.send(TrayEvent::Command(c));
                }
            }
        }

        fn event_group(
            &self,
            events: Vec<(i32, String, OwnedValue, u32)>,
        ) -> zbus::fdo::Result<Vec<i32>> {
            for (id, event_id, data, ts) in events {
                self.event(id, &event_id, data, ts);
            }
            Ok(Vec::new())
        }

        fn about_to_show(&self, _id: i32) -> zbus::fdo::Result<bool> {
            Ok(false)
        }

        fn about_to_show_group(&self, _ids: Vec<i32>) -> zbus::fdo::Result<(Vec<i32>, Vec<i32>)> {
            Ok((Vec::new(), Vec::new()))
        }

        #[zbus(signal)]
        async fn layout_updated(
            ctxt: &SignalContext<'_>,
            revision: u32,
            parent: i32,
        ) -> zbus::Result<()>;
    }

    async fn register_with_watcher(conn: &Connection, service_name: &str) -> bool {
        let res = conn
            .call_method(
                Some(WATCHER_SERVICE),
                WATCHER_PATH,
                Some(WATCHER_SERVICE),
                "RegisterStatusNotifierItem",
                &(service_name,),
            )
            .await;
        match res {
            Ok(_) => {
                debug!(%service_name, "Registered Linux StatusNotifierItem with watcher");
                true
            }
            Err(err) => {
                debug!(%err, "StatusNotifierWatcher unavailable right now");
                false
            }
        }
    }

    pub fn spawn_linux_tray(
        initial: TrayMenuState,
        event_tx: mpsc::UnboundedSender<TrayEvent>,
    ) -> LinuxTrayHandle {
        let (tx, mut rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let conn = match Connection::session().await {
                Ok(c) => c,
                Err(err) => {
                    warn!(%err, "Could not connect to D-Bus session bus for system tray");
                    let _ = event_tx.send(TrayEvent::WatcherReady(false));
                    return;
                }
            };

            let shared = Arc::new(RwLock::new(SharedTrayData {
                state: initial,
                revision: 1,
                icon_theme_path: detect_icon_theme_dir(),
            }));

            let sni = StatusNotifierItemService {
                shared: shared.clone(),
                event_tx: event_tx.clone(),
            };
            let menu = DbusMenuService {
                shared: shared.clone(),
                event_tx: event_tx.clone(),
            };

            if let Err(err) = conn.object_server().at(SNI_OBJECT_PATH, sni).await {
                warn!(%err, "Failed to export StatusNotifierItem object");
                let _ = event_tx.send(TrayEvent::WatcherReady(false));
                return;
            }
            if let Err(err) = conn.object_server().at(MENU_OBJECT_PATH, menu).await {
                warn!(%err, "Failed to export com.canonical.dbusmenu object");
                let _ = event_tx.send(TrayEvent::WatcherReady(false));
                return;
            }

            let bus_name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
            if let Err(err) = conn.request_name(bus_name.as_str()).await {
                warn!(%err, %bus_name, "Failed to claim StatusNotifierItem D-Bus name");
            }

            let registered = register_with_watcher(&conn, &bus_name).await;
            let _ = event_tx.send(TrayEvent::WatcherReady(registered));

            let dbus_proxy = DBusProxy::new(&conn).await.ok();
            let mut name_changes = match dbus_proxy.as_ref() {
                Some(p) => p.receive_name_owner_changed().await.ok(),
                None => None,
            };

            loop {
                tokio::select! {
                    maybe_state = rx.recv() => {
                        let Some(next_state) = maybe_state else {
                            break;
                        };
                        let (rev, icon_changed, tooltip_changed) = {
                            let mut guard = shared.write().expect("tray lock");
                            if guard.state == next_state {
                                continue;
                            }
                            let icon_changed = guard.state.backend_running != next_state.backend_running
                                || guard.state.unread_count != next_state.unread_count;
                            let tooltip_changed = guard.state.status_summary != next_state.status_summary;
                            guard.state = next_state;
                            guard.revision = guard.revision.wrapping_add(1).max(1);
                            (guard.revision, icon_changed, tooltip_changed)
                        };

                        if let Ok(iface) = conn.object_server().interface::<_, DbusMenuService>(MENU_OBJECT_PATH).await {
                            let _ = DbusMenuService::layout_updated(iface.signal_context(), rev, 0).await;
                        }
                        if icon_changed || tooltip_changed {
                            if let Ok(iface) = conn
                                .object_server()
                                .interface::<_, StatusNotifierItemService>(SNI_OBJECT_PATH)
                                .await
                            {
                                if icon_changed {
                                    let _ = StatusNotifierItemService::new_icon(
                                        iface.signal_context(),
                                    )
                                    .await;
                                }
                                if tooltip_changed {
                                    let _ = StatusNotifierItemService::new_tool_tip(
                                        iface.signal_context(),
                                    )
                                    .await;
                                }
                            }
                        }
                    }
                    maybe_change = async {
                        match name_changes.as_mut() {
                            Some(stream) => stream.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        let Some(sig) = maybe_change else {
                            name_changes = None;
                            continue;
                        };
                        if let Ok(args) = sig.args() {
                            if args.name().as_str() == WATCHER_SERVICE {
                                if args.new_owner().is_some() {
                                    let ok = register_with_watcher(&conn, &bus_name).await;
                                    let _ = event_tx.send(TrayEvent::WatcherReady(ok));
                                } else {
                                    let _ = event_tx.send(TrayEvent::WatcherReady(false));
                                }
                            }
                        }
                    }
                }
            }
        });
        LinuxTrayHandle { tx }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use zbus::zvariant::Type;

        #[test]
        fn dbusmenu_layout_signature_matches_spec() {
            assert_eq!(
                <(u32, DbusLayoutNode)>::signature().as_str(),
                "(u(ia{sv}av))"
            );
        }

        #[test]
        fn tray_menu_builds_dynamic_labels_and_commands() {
            let shared = SharedTrayData {
                state: TrayMenuState {
                    window_visible: false,
                    backend_running: true,
                    can_start: true,
                    notifications_paused: true,
                    keep_in_tray: true,
                    status_summary: "ANCS active: Ar".to_string(),
                    unread_count: 2,
                    recent_notifications: vec![TrayNotificationSummary {
                        uid: 7,
                        headline: "WhatsApp • Budi".to_string(),
                        bundle_id: "net.whatsapp.WhatsApp".to_string(),
                    }],
                },
                revision: 3,
                icon_theme_path: String::new(),
            };
            let (root, commands) = shared.build_menu();
            assert_eq!(root.id, 0);
            assert!(find_node(&root, ITEM_ID_TOGGLE_WINDOW).is_some());
            assert!(find_node(&root, ITEM_ID_RECENT_BASE).is_some());
            assert_eq!(
                commands.get(&ITEM_ID_RECENT_BASE),
                Some(&TrayCommand::OpenNotificationBundle(
                    "net.whatsapp.WhatsApp".to_string()
                ))
            );
            assert_eq!(commands.get(&ITEM_ID_QUIT), Some(&TrayCommand::Quit));

            let serialized = serialize_menu_node(&root, -1, &[]);
            assert_eq!(serialized.0, 0);
            assert!(!serialized.2.is_empty());
        }

        #[test]
        fn tray_icon_argb32_renders_valid_dimensions_and_alpha() {
            let (w, h, bytes) = render_tray_icon_argb32(32, true, 1);
            assert_eq!((w, h), (32, 32));
            assert_eq!(bytes.len(), 32 * 32 * 4);
            let center_idx = (16 * 32 + 16) * 4;
            assert!(bytes[center_idx] > 200);
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub use linux_tray::{
    spawn_linux_tray, LinuxTrayHandle, TrayCommand, TrayEvent, TrayMenuState,
    TrayNotificationSummary,
};
