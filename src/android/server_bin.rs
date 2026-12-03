// language: Rust, file: src/android/server_bin.rs
//! Locates or downloads & SHA-256-verifies `scrcpy-server` v5.0.1.

use crate::updater::sha256_hex_file;
use anyhow::{bail, Context, Result};
use std::{env, fs, path::PathBuf, process::Stdio};
use tracing::info;

pub const SCRCPY_SERVER_VERSION: &str = "5.0.1";
pub const SCRCPY_SERVER_SHA256: &str =
    "764eb6f79811d5211fe9df341120882ba9994c7a61b897d7bf3fb662e53bc536";
pub const SCRCPY_SERVER_URL: &str =
    "https://github.com/Genymobile/scrcpy/releases/download/v5.0.1/scrcpy-server-v5.0.1";

fn cache_server_path() -> Result<PathBuf> {
    #[cfg(target_os = "macos")]
    let base = {
        let home = env::var_os("HOME").context("HOME is not set")?;
        PathBuf::from(home).join("Library/Caches/iphone-mirror")
    };
    #[cfg(not(target_os = "macos"))]
    let base = if let Some(xdg) = env::var_os("XDG_CACHE_HOME") {
        PathBuf::from(xdg).join("iphone-mirror")
    } else {
        let home = env::var_os("HOME").context("HOME is not set")?;
        PathBuf::from(home).join(".cache/iphone-mirror")
    };
    Ok(base.join(format!("scrcpy-server-v{SCRCPY_SERVER_VERSION}")))
}

fn system_scrcpy_matches_version() -> bool {
    let Ok(out) = std::process::Command::new("scrcpy")
        .arg("--version")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
    else {
        return false;
    };
    out.status.success()
        && String::from_utf8_lossy(&out.stdout)
            .lines()
            .next()
            .is_some_and(|first| first.contains(&format!("scrcpy {SCRCPY_SERVER_VERSION}")))
}

pub async fn resolve_scrcpy_server() -> Result<PathBuf> {
    if let Some(custom) = env::var_os("IPHONE_MIRROR_SCRCPY_SERVER") {
        let p = PathBuf::from(custom);
        if p.is_file() {
            return Ok(p);
        }
        bail!(
            "IPHONE_MIRROR_SCRCPY_SERVER points to missing file: {}",
            p.display()
        );
    }

    let system_candidates = [
        "/usr/share/scrcpy/scrcpy-server",
        "/usr/local/share/scrcpy/scrcpy-server",
        "/opt/homebrew/share/scrcpy/scrcpy-server",
    ];
    for candidate in system_candidates {
        let path = PathBuf::from(candidate);
        if !path.is_file() {
            continue;
        }
        if let Ok(hex) = sha256_hex_file(&path) {
            if hex == SCRCPY_SERVER_SHA256 {
                return Ok(path);
            }
        }
        // Distro-packaged scrcpy-server built from source has identical protocol even with different JAR timestamps.
        if system_scrcpy_matches_version() {
            return Ok(path);
        }
    }

    let cached = cache_server_path()?;
    if cached.is_file() {
        if let Ok(hex) = sha256_hex_file(&cached) {
            if hex == SCRCPY_SERVER_SHA256 {
                return Ok(cached);
            }
        }
        let _ = fs::remove_file(&cached);
    }

    if let Some(parent) = cached.parent() {
        fs::create_dir_all(parent)?;
    }

    info!(version = SCRCPY_SERVER_VERSION, "Downloading scrcpy-server");
    let tmp = cached.with_extension(format!("part.{}", std::process::id()));
    let output = tokio::process::Command::new("curl")
        .args([
            "-fsSL",
            "--connect-timeout",
            "15",
            "--max-time",
            "120",
            "-o",
        ])
        .arg(&tmp)
        .arg(SCRCPY_SERVER_URL)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .context("Failed to execute curl to download scrcpy-server")?;
    if !output.status.success() {
        let _ = fs::remove_file(&tmp);
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "Failed to download scrcpy-server v{SCRCPY_SERVER_VERSION}: {}",
            stderr.trim()
        );
    }

    let hex = sha256_hex_file(&tmp)?;
    if hex != SCRCPY_SERVER_SHA256 {
        let _ = fs::remove_file(&tmp);
        bail!(
            "SHA-256 verification failed for downloaded scrcpy-server (expected {SCRCPY_SERVER_SHA256}, got {hex})"
        );
    }
    fs::rename(&tmp, &cached)?;
    Ok(cached)
}
