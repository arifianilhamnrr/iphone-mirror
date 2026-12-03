// language: Rust, file: src/android/adb.rs
//! ADB executable discovery, device scanning, and Wireless ADB pairing helpers.

use anyhow::{bail, Context, Result};
use std::{env, path::PathBuf, process::Stdio, time::Duration};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdbDevice {
    pub serial: String,
    pub state: String,
    pub model: Option<String>,
    pub device_codename: Option<String>,
}

impl AdbDevice {
    pub fn is_network(&self) -> bool {
        self.serial.contains(':') || self.serial.contains("._adb")
    }

    pub fn friendly_name(&self) -> String {
        if let Some(model) = &self.model {
            let clean = model.replace('_', " ").trim().to_string();
            if !clean.is_empty() {
                return clean;
            }
        }
        if let Some(code) = &self.device_codename {
            let clean = code.trim();
            if !clean.is_empty() {
                return clean.to_string();
            }
        }
        "Android Device".to_string()
    }
}

pub fn find_adb_binary() -> Option<PathBuf> {
    if let Some(override_path) = env::var_os("IPHONE_MIRROR_ADB_PATH") {
        let p = PathBuf::from(override_path);
        if p.is_file() {
            return Some(p);
        }
    }

    if let Some(path_env) = env::var_os("PATH") {
        for dir in env::split_paths(&path_env) {
            let candidate = dir.join("adb");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let mut fallback = vec![
        PathBuf::from("/usr/bin/adb"),
        PathBuf::from("/usr/local/bin/adb"),
        PathBuf::from("/opt/homebrew/bin/adb"),
    ];
    if let Some(home) = env::var_os("HOME") {
        let h = PathBuf::from(home);
        fallback.push(h.join("Library/Android/sdk/platform-tools/adb"));
        fallback.push(h.join("Android/Sdk/platform-tools/adb"));
    }

    fallback.into_iter().find(|p| p.is_file())
}

pub fn parse_adb_devices_output(stdout: &str) -> Vec<AdbDevice> {
    let mut devices = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("List of devices") || trimmed.starts_with('*')
        {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(serial) = parts.next() else {
            continue;
        };
        let Some(state) = parts.next() else {
            continue;
        };
        let mut model = None;
        let mut device_codename = None;
        for token in parts {
            if let Some(val) = token.strip_prefix("model:") {
                model = Some(val.to_string());
            } else if let Some(val) = token.strip_prefix("device:") {
                device_codename = Some(val.to_string());
            }
        }
        devices.push(AdbDevice {
            serial: serial.to_string(),
            state: state.to_string(),
            model,
            device_codename,
        });
    }
    devices
}

pub async fn discover_connected_devices() -> Vec<AdbDevice> {
    let Some(adb) = find_adb_binary() else {
        return Vec::new();
    };
    let Ok(Ok(out)) = tokio::time::timeout(
        Duration::from_millis(900),
        tokio::process::Command::new(adb)
            .args(["devices", "-l"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output(),
    )
    .await
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_adb_devices_output(&text)
        .into_iter()
        .filter(|d| d.state == "device")
        .collect()
}

pub fn parse_ipv4_from_ip_output(output: &str) -> Option<String> {
    // Handles both:
    // - `ip -f inet addr show wlan0`: `    inet 192.168.1.42/24 brd ...`
    // - `ip route`: `... src 192.168.1.42 ...`
    for line in output.lines() {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        for pair in tokens.windows(2) {
            if pair[0] == "inet" || pair[0] == "src" {
                let candidate = pair[1].split('/').next().unwrap_or("");
                if is_valid_lan_ipv4(candidate) {
                    return Some(candidate.to_string());
                }
            }
        }
    }
    None
}

fn is_valid_lan_ipv4(s: &str) -> bool {
    let Ok(addr) = s.parse::<std::net::Ipv4Addr>() else {
        return false;
    };
    !addr.is_loopback() && !addr.is_unspecified()
}

pub async fn select_device(requested_serial: Option<&str>, prefer_wifi: bool) -> Result<AdbDevice> {
    let devices = discover_connected_devices().await;
    if let Some(serial) = requested_serial {
        if let Some(found) = devices.iter().find(|d| d.serial == serial) {
            return Ok(found.clone());
        }
    }
    if prefer_wifi {
        if let Some(net) = devices.iter().find(|d| d.is_network()) {
            return Ok(net.clone());
        }
    }
    if let Some(usb) = devices.iter().find(|d| !d.is_network()) {
        return Ok(usb.clone());
    }
    devices
        .into_iter()
        .next()
        .context("No ready Android device found via ADB. Enable USB Debugging and unlock your Android phone.")
}

pub async fn pair_wireless_adb(requested_serial: Option<&str>) -> Result<String> {
    let adb = find_adb_binary().context("ADB (`adb`) binary not found in PATH")?;
    let devices = discover_connected_devices().await;
    let usb = if let Some(serial) = requested_serial {
        devices
            .into_iter()
            .find(|d| d.serial == serial && !d.is_network())
    } else {
        devices.into_iter().find(|d| !d.is_network())
    }
    .context("Connect your Android phone over USB with USB Debugging enabled first.")?;

    let mut ip = None;
    for args in [
        [
            "-s",
            &usb.serial,
            "shell",
            "ip",
            "-f",
            "inet",
            "addr",
            "show",
            "wlan0",
        ]
        .as_slice(),
        ["-s", &usb.serial, "shell", "ip", "route"].as_slice(),
    ] {
        if let Ok(out) = tokio::process::Command::new(&adb)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .await
        {
            if out.status.success() {
                ip = parse_ipv4_from_ip_output(&String::from_utf8_lossy(&out.stdout));
                if ip.is_some() {
                    break;
                }
            }
        }
    }
    let ip = ip.context(
        "Could not determine Android Wi-Fi IPv4 address. Ensure the phone is connected to Wi-Fi.",
    )?;

    let tcpip_out = tokio::process::Command::new(&adb)
        .args(["-s", &usb.serial, "tcpip", "5555"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .context("Failed to execute `adb tcpip 5555`")?;
    if !tcpip_out.status.success() {
        let stderr = String::from_utf8_lossy(&tcpip_out.stderr);
        bail!("adb tcpip failed: {}", stderr.trim());
    }

    let endpoint = format!("{ip}:5555");
    for attempt in 0..4 {
        tokio::time::sleep(Duration::from_millis(if attempt == 0 { 650 } else { 500 })).await;
        let conn_out = tokio::process::Command::new(&adb)
            .args(["connect", &endpoint])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await
            .context("Failed to execute `adb connect`")?;
        let combined = format!(
            "{} {}",
            String::from_utf8_lossy(&conn_out.stdout),
            String::from_utf8_lossy(&conn_out.stderr)
        );
        if conn_out.status.success() && combined.to_ascii_lowercase().contains("connected") {
            return Ok(format!(
                "Wireless ADB connected at {endpoint}. You can unplug USB now."
            ));
        }
    }

    bail!("Timed out connecting to Wireless ADB at {endpoint}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_adb_devices_usb_wifi_and_filters_states() {
        let raw = "\
* daemon started successfully
List of devices attached
RFCW30ABCDE            device usb:1-2 product:gts9p model:SM_X810 device:gts9pwifi transport_id:4
192.168.1.50:5555      device product:shiba model:Pixel_8 device:shiba transport_id:5
99887766               unauthorized usb:1-3 transport_id:6
";
        let parsed = parse_adb_devices_output(raw);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].serial, "RFCW30ABCDE");
        assert!(!parsed[0].is_network());
        assert_eq!(parsed[0].friendly_name(), "SM X810");

        assert_eq!(parsed[1].serial, "192.168.1.50:5555");
        assert!(parsed[1].is_network());
        assert_eq!(parsed[1].friendly_name(), "Pixel 8");

        assert_eq!(parsed[2].state, "unauthorized");
    }

    #[test]
    fn parses_ipv4_from_ip_addr_and_route() {
        let ip_addr = "    inet 192.168.1.88/24 brd 192.168.1.255 scope global wlan0\n";
        assert_eq!(
            parse_ipv4_from_ip_output(ip_addr),
            Some("192.168.1.88".to_string())
        );

        let route = "192.168.1.0/24 dev wlan0 proto kernel scope link src 192.168.1.99\n";
        assert_eq!(
            parse_ipv4_from_ip_output(route),
            Some("192.168.1.99".to_string())
        );
    }
}
