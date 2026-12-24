// language: Rust, file: src/updater.rs
//! GitHub Releases update checker and verified in-app auto-updater.

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    env, fs,
    io::Read,
    path::{Path, PathBuf},
    process::Stdio,
};

pub const GITHUB_RELEASES_API: &str =
    "https://api.github.com/repos/arifianilhamnrr/iphone-mirror/releases/latest";

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GitHubReleaseAsset {
    pub name: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub digest: Option<String>,
    #[serde(default)]
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GitHubRelease {
    pub tag_name: String,
    pub html_url: String,
    #[serde(default)]
    pub assets: Vec<GitHubReleaseAsset>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableUpdate {
    pub version: String,
    pub url: String,
    pub assets: Vec<GitHubReleaseAsset>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinuxUpdatePackageKind {
    AppImage { path: PathBuf },
    TarballBinary { target_exe: PathBuf },
    DebPackage { target_exe: PathBuf },
    RpmPackage { target_exe: PathBuf },
    SystemBinary { target_exe: PathBuf },
}

pub fn parse_semver(tag: &str) -> Vec<u32> {
    let cleaned = tag
        .trim()
        .trim_start_matches(['v', 'V'])
        .split('-')
        .next()
        .unwrap_or("");
    cleaned
        .split('.')
        .take(3)
        .map(|part| part.parse::<u32>().unwrap_or(0))
        .collect()
}

pub fn is_newer_version(remote_tag: &str, local_version: &str, local_is_beta: bool) -> bool {
    let remote = parse_semver(remote_tag);
    let local = parse_semver(local_version);
    let count = remote.len().max(local.len()).max(3);
    for i in 0..count {
        let r = remote.get(i).copied().unwrap_or(0);
        let l = local.get(i).copied().unwrap_or(0);
        if r != l {
            return r > l;
        }
    }
    let lower = remote_tag.to_ascii_lowercase();
    let remote_pre = lower.contains("beta") || lower.contains("alpha") || lower.contains("rc");
    local_is_beta && !remote_pre
}

pub async fn fetch_latest_release() -> Result<GitHubRelease, String> {
    let output = tokio::process::Command::new("curl")
        .args([
            "-fsSL",
            "--connect-timeout",
            "10",
            "--max-time",
            "15",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            "User-Agent: iphone-mirror",
            GITHUB_RELEASES_API,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .map_err(|_| "Update check failed. Check your internet connection.".to_string())?;
    if !output.status.success() {
        return Err("Update check failed. Check your internet connection.".to_string());
    }
    serde_json::from_slice::<GitHubRelease>(&output.stdout)
        .map_err(|_| "Could not parse GitHub release response.".to_string())
}

pub async fn check_github_updates() -> (Result<Option<AvailableUpdate>, String>, String) {
    let release = match fetch_latest_release().await {
        Ok(rel) => rel,
        Err(err) => {
            let short = if err.contains("parse") {
                "Invalid release response."
            } else {
                "Update check failed."
            };
            return (Err(err), short.to_string());
        }
    };

    let current = env!("CARGO_PKG_VERSION");
    let local_beta = current.to_ascii_lowercase().contains("beta");
    let clean_remote = release
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();

    if is_newer_version(&release.tag_name, current, local_beta) {
        let msg = format!("Update available: v{clean_remote}");
        (
            Ok(Some(AvailableUpdate {
                version: clean_remote,
                url: release.html_url,
                assets: release.assets,
            })),
            msg,
        )
    } else {
        (Ok(None), format!("You're up to date (v{current})."))
    }
}

pub fn parse_sha256sums(contents: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(rest) = parts.next() else {
            continue;
        };
        let hex = hash.trim().to_ascii_lowercase();
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let filename = rest
            .trim()
            .trim_start_matches('*')
            .trim_start_matches("./")
            .rsplit('/')
            .next()
            .unwrap_or("")
            .trim();
        if !filename.is_empty() {
            map.insert(filename.to_string(), hex);
        }
    }
    map
}

pub fn extract_asset_sha256_digest(digest: Option<&str>) -> Option<String> {
    let raw = digest?.trim();
    let hex = raw
        .strip_prefix("sha256:")
        .or_else(|| raw.strip_prefix("SHA256:"))?;
    let lower = hex.trim().to_ascii_lowercase();
    if lower.len() == 64 && lower.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(lower)
    } else {
        None
    }
}

pub fn sha256_hex_bytes(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    format_hex(&digest)
}

pub fn sha256_hex_file(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)
        .with_context(|| format!("Failed to open {} for SHA-256 check", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format_hex(&hasher.finalize()))
}

fn format_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn verify_sha256_against_sources(
    actual_hex: &str,
    asset: &GitHubReleaseAsset,
    checksums_txt: Option<&str>,
) -> Result<()> {
    let actual = actual_hex.trim().to_ascii_lowercase();
    let mut verified_sources = 0usize;

    if let Some(expected_digest) = extract_asset_sha256_digest(asset.digest.as_deref()) {
        if actual != expected_digest {
            bail!(
                "SHA-256 verification failed for {} (expected {}, got {})",
                asset.name,
                expected_digest,
                actual
            );
        }
        verified_sources += 1;
    }

    if let Some(txt) = checksums_txt {
        let map = parse_sha256sums(txt);
        if let Some(expected_sum) = map.get(&asset.name) {
            if actual != *expected_sum {
                bail!(
                    "Checksum mismatch in SHA256SUMS for {} (expected {}, got {})",
                    asset.name,
                    expected_sum,
                    actual
                );
            }
            verified_sources += 1;
        }
    }

    if verified_sources == 0 {
        bail!(
            "Release does not include a SHA-256 checksum for {}; install manually from GitHub Releases.",
            asset.name
        );
    }

    Ok(())
}

fn asset_matches_arch(name: &str, arch: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    match arch {
        "x86_64" => lower.contains("x86_64") || lower.contains("amd64"),
        "aarch64" => lower.contains("aarch64") || lower.contains("arm64"),
        other => lower.contains(&other.to_ascii_lowercase()),
    }
}

pub fn select_linux_assets<'a>(
    assets: &'a [GitHubReleaseAsset],
    kind: &LinuxUpdatePackageKind,
    arch: &str,
) -> Result<(&'a GitHubReleaseAsset, Option<&'a GitHubReleaseAsset>)> {
    let checksum_asset = assets
        .iter()
        .find(|a| {
            let l = a.name.to_ascii_lowercase();
            l.starts_with("sha256sums") && l.contains("linux") && asset_matches_arch(&a.name, arch)
        })
        .or_else(|| {
            assets
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
        });

    let find_tarball = || {
        assets.iter().find(|a| {
            let l = a.name.to_ascii_lowercase();
            l.ends_with(".tar.gz") && l.contains("linux") && asset_matches_arch(&a.name, arch)
        })
    };

    let main_asset = match kind {
        LinuxUpdatePackageKind::AppImage { .. } => assets
            .iter()
            .find(|a| {
                a.name.to_ascii_lowercase().ends_with(".appimage")
                    && asset_matches_arch(&a.name, arch)
            })
            .context("No matching Linux AppImage asset found in this release")?,
        LinuxUpdatePackageKind::DebPackage { .. } => assets
            .iter()
            .find(|a| {
                a.name.to_ascii_lowercase().ends_with(".deb") && asset_matches_arch(&a.name, arch)
            })
            .context("No matching .deb package found in this release")?,
        LinuxUpdatePackageKind::RpmPackage { .. } => assets
            .iter()
            .find(|a| {
                a.name.to_ascii_lowercase().ends_with(".rpm") && asset_matches_arch(&a.name, arch)
            })
            .context("No matching .rpm package found in this release")?,
        LinuxUpdatePackageKind::TarballBinary { .. }
        | LinuxUpdatePackageKind::SystemBinary { .. } => find_tarball()
            .context("No matching Linux .tar.gz release archive found for this architecture")?,
    };

    Ok((main_asset, checksum_asset))
}

#[cfg(not(target_os = "macos"))]
mod linux_install {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct TempDirGuard(PathBuf);

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn command_exists(name: &str) -> bool {
        std::process::Command::new("sh")
            .args(["-c", "command -v \"$1\" >/dev/null 2>&1", "which", name])
            .status()
            .is_ok_and(|s| s.success())
    }

    fn is_dir_writable(dir: &Path) -> bool {
        let probe = dir.join(format!(".iphone-mirror-probe-{}", std::process::id()));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
        {
            Ok(file) => {
                drop(file);
                let _ = fs::remove_file(&probe);
                true
            }
            Err(_) => false,
        }
    }

    /// Create an exclusively owned staging directory with `0700` permissions.
    ///
    /// The name is randomized and the directory is created with `mkdir(2)`
    /// semantics (fails if it already exists), so another local user cannot
    /// pre-create a world-writable directory at a predictable path and swap the
    /// verified download for their own payload between verification and install.
    fn create_private_staging_dir() -> Result<PathBuf> {
        use std::fs::DirBuilder;
        use std::os::unix::fs::DirBuilderExt;

        let base = env::temp_dir();
        for _ in 0..16 {
            let token: u128 =
                (u128::from(std::process::id()) << 64) | u128::from(rand::random::<u64>());
            let candidate = base.join(format!("iphone-mirror-update-{token:032x}"));
            match DirBuilder::new()
                .recursive(false)
                .mode(0o700)
                .create(&candidate)
            {
                Ok(()) => return Ok(candidate),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(err).with_context(|| {
                        format!("Failed to create staging directory {}", candidate.display())
                    })
                }
            }
        }
        bail!("Could not create a private update staging directory after several attempts")
    }

    fn is_owned_by_dpkg(path: &Path) -> bool {
        std::process::Command::new("dpkg")
            .arg("-S")
            .arg(path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    fn is_owned_by_rpm(path: &Path) -> bool {
        std::process::Command::new("rpm")
            .arg("-qf")
            .arg(path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    pub fn detect_linux_update_target() -> Result<LinuxUpdatePackageKind> {
        if let Some(appimage_os) = env::var_os("APPIMAGE") {
            let appimage_path = PathBuf::from(appimage_os);
            if appimage_path.is_file() {
                return Ok(LinuxUpdatePackageKind::AppImage {
                    path: appimage_path,
                });
            }
        }

        let current = env::current_exe().context("Failed to locate current executable")?;
        let target_exe = fs::canonicalize(&current).unwrap_or(current);
        let parent = target_exe
            .parent()
            .context("Current executable has no parent directory")?;

        if is_dir_writable(parent) {
            return Ok(LinuxUpdatePackageKind::TarballBinary { target_exe });
        }

        if is_owned_by_dpkg(&target_exe) {
            return Ok(LinuxUpdatePackageKind::DebPackage { target_exe });
        }
        if is_owned_by_rpm(&target_exe) {
            return Ok(LinuxUpdatePackageKind::RpmPackage { target_exe });
        }

        Ok(LinuxUpdatePackageKind::SystemBinary { target_exe })
    }

    async fn download_to_file(url: &str, dest: &Path) -> Result<()> {
        let output = tokio::process::Command::new("curl")
            .args([
                "-fsSL",
                "--connect-timeout",
                "15",
                "--max-time",
                "300",
                "-H",
                "User-Agent: iphone-mirror",
                "-o",
            ])
            .arg(dest)
            .arg(url)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await
            .with_context(|| format!("Failed to launch curl for {url}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!(
                "Failed to download {}: {}",
                url,
                if stderr.trim().is_empty() {
                    format!("exit status {}", output.status)
                } else {
                    stderr.trim().to_string()
                }
            );
        }
        Ok(())
    }

    pub(super) fn find_file_recursive(
        root: &Path,
        filename: &str,
        max_depth: usize,
    ) -> Option<PathBuf> {
        let entries = fs::read_dir(root).ok()?;
        let mut subdirs = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() && path.file_name().and_then(|n| n.to_str()) == Some(filename) {
                return Some(path);
            }
            if max_depth > 0 && path.is_dir() {
                subdirs.push(path);
            }
        }
        for dir in subdirs {
            if let Some(found) = find_file_recursive(&dir, filename, max_depth - 1) {
                return Some(found);
            }
        }
        None
    }

    pub(super) fn atomic_replace_executable(src: &Path, dest: &Path) -> Result<()> {
        let parent = dest
            .parent()
            .context("Destination executable has no parent directory")?;
        let file_name = dest
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("iphone-mirror");
        let staged = parent.join(format!(".{file_name}.update.{}", std::process::id()));
        if let Err(err) = fs::copy(src, &staged) {
            let _ = fs::remove_file(&staged);
            return Err(err)
                .with_context(|| format!("Failed to stage binary at {}", staged.display()));
        }
        if let Err(err) = fs::set_permissions(&staged, fs::Permissions::from_mode(0o755)) {
            let _ = fs::remove_file(&staged);
            return Err(err).context("Failed to mark updated binary executable");
        }
        if let Err(err) = fs::rename(&staged, dest) {
            let _ = fs::remove_file(&staged);
            return Err(err)
                .with_context(|| format!("Failed to replace executable at {}", dest.display()));
        }
        Ok(())
    }

    fn update_user_desktop_icon(extract_dir: &Path) {
        let Some(icon_src) = find_file_recursive(extract_dir, "AppIcon.png", 3) else {
            return;
        };
        let xdg_data = env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
        let Some(data_dir) = xdg_data else {
            return;
        };
        let icon_dir = data_dir.join("icons/hicolor/512x512/apps");
        if icon_dir.exists() && is_dir_writable(&icon_dir) {
            let _ = fs::copy(icon_src, icon_dir.join("iphone-mirror.png"));
        }
    }

    async fn run_privileged_command(
        program: &str,
        args: &[&Path],
        allow_gui_elevation: bool,
    ) -> Result<()> {
        let is_root = fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("Uid:"))
                    .and_then(|l| l.split_whitespace().nth(2))
                    .map(|euid| euid == "0")
            })
            .unwrap_or(false);

        let mut cmd = if is_root {
            let mut c = tokio::process::Command::new(program);
            c.args(args);
            c
        } else if allow_gui_elevation && command_exists("pkexec") {
            let mut c = tokio::process::Command::new("pkexec");
            c.arg(program).args(args);
            c
        } else if !allow_gui_elevation && command_exists("sudo") {
            let mut c = tokio::process::Command::new("sudo");
            c.arg(program).args(args);
            c
        } else {
            bail!(
                "System-wide update requires root privileges. Run `sudo iphone-mirror update` or download manually from GitHub Releases."
            );
        };

        let status = cmd
            .status()
            .await
            .with_context(|| format!("Failed to invoke {program}"))?;
        if !status.success() {
            bail!("Privileged update installer exited with {status}");
        }
        Ok(())
    }

    pub async fn install_github_update<F>(
        update: &AvailableUpdate,
        allow_gui_elevation: bool,
        mut on_progress: F,
    ) -> Result<PathBuf>
    where
        F: FnMut(&str) + Send,
    {
        if update.assets.is_empty() {
            bail!("No release assets were attached to v{}.", update.version);
        }

        let target = detect_linux_update_target()?;
        let (main_asset, checksum_asset) =
            select_linux_assets(&update.assets, &target, env::consts::ARCH)?;

        let staging_dir = TempDirGuard(create_private_staging_dir()?);

        on_progress(&format!("Downloading v{}…", update.version));
        let downloaded_asset = staging_dir.0.join(&main_asset.name);
        download_to_file(&main_asset.browser_download_url, &downloaded_asset).await?;

        let checksums_txt = if let Some(sum_asset) = checksum_asset {
            let sum_path = staging_dir.0.join(&sum_asset.name);
            if download_to_file(&sum_asset.browser_download_url, &sum_path)
                .await
                .is_ok()
            {
                fs::read_to_string(&sum_path).ok()
            } else {
                None
            }
        } else {
            None
        };

        on_progress("Verifying SHA-256…");
        let actual_sha = sha256_hex_file(&downloaded_asset)?;
        verify_sha256_against_sources(&actual_sha, main_asset, checksums_txt.as_deref())?;

        on_progress("Installing update…");
        match target {
            LinuxUpdatePackageKind::AppImage { path } => {
                if !is_dir_writable(
                    path.parent()
                        .context("AppImage path has no parent directory")?,
                ) {
                    bail!(
                        "AppImage directory {} is not writable.",
                        path.parent().unwrap_or(&path).display()
                    );
                }
                atomic_replace_executable(&downloaded_asset, &path)?;
                Ok(path)
            }
            LinuxUpdatePackageKind::TarballBinary { target_exe } => {
                let extract_dir = staging_dir.0.join("extracted");
                fs::create_dir_all(&extract_dir)?;
                let tar_status = tokio::process::Command::new("tar")
                    .args(["-xzf"])
                    .arg(&downloaded_asset)
                    .arg("-C")
                    .arg(&extract_dir)
                    .status()
                    .await
                    .context("Failed to execute tar")?;
                if !tar_status.success() {
                    bail!(
                        "Failed to extract {} (tar exited with {tar_status})",
                        main_asset.name
                    );
                }
                let new_bin = find_file_recursive(&extract_dir, "iphone-mirror", 2)
                    .context("Extracted release archive did not contain 'iphone-mirror' binary")?;
                atomic_replace_executable(&new_bin, &target_exe)?;
                update_user_desktop_icon(&extract_dir);
                Ok(target_exe)
            }
            LinuxUpdatePackageKind::DebPackage { target_exe } => {
                run_privileged_command(
                    "dpkg",
                    &[Path::new("-i"), &downloaded_asset],
                    allow_gui_elevation,
                )
                .await?;
                Ok(target_exe)
            }
            LinuxUpdatePackageKind::RpmPackage { target_exe } => {
                run_privileged_command(
                    "rpm",
                    &[
                        Path::new("-Uvh"),
                        Path::new("--replacepkgs"),
                        &downloaded_asset,
                    ],
                    allow_gui_elevation,
                )
                .await?;
                Ok(target_exe)
            }
            LinuxUpdatePackageKind::SystemBinary { target_exe } => {
                let extract_dir = staging_dir.0.join("extracted");
                fs::create_dir_all(&extract_dir)?;
                let tar_status = tokio::process::Command::new("tar")
                    .args(["-xzf"])
                    .arg(&downloaded_asset)
                    .arg("-C")
                    .arg(&extract_dir)
                    .status()
                    .await
                    .context("Failed to execute tar")?;
                if !tar_status.success() {
                    bail!(
                        "Failed to extract {} (tar exited with {tar_status})",
                        main_asset.name
                    );
                }
                let new_bin = find_file_recursive(&extract_dir, "iphone-mirror", 2)
                    .context("Extracted release archive did not contain 'iphone-mirror' binary")?;
                run_privileged_command(
                    "install",
                    &[Path::new("-m"), Path::new("0755"), &new_bin, &target_exe],
                    allow_gui_elevation,
                )
                .await?;
                Ok(target_exe)
            }
        }
    }

    pub fn spawn_detached_relaunch(exe_path: &Path) -> Result<()> {
        let exe_str = exe_path
            .to_str()
            .context("Updated executable path is not valid UTF-8")?;
        std::process::Command::new("/bin/sh")
            .args([
                "-c",
                "trap '' HUP; sleep 0.4 && exec \"$1\"",
                "iphone-mirror-relaunch",
                exe_str,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("Failed to schedule application restart")?;
        Ok(())
    }
}

#[cfg(not(target_os = "macos"))]
pub use linux_install::{
    detect_linux_update_target, install_github_update, spawn_detached_relaunch,
};

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_assets() -> Vec<GitHubReleaseAsset> {
        vec![
            GitHubReleaseAsset {
                name: "iPhone-Mirror-v0.5.1-linux-x86_64.tar.gz".to_string(),
                browser_download_url: "https://example.com/linux.tar.gz".to_string(),
                digest: Some(format!("sha256:{}", "a".repeat(64))),
                size: 7_000_000,
            },
            GitHubReleaseAsset {
                name: "iPhone-Mirror-v0.5.1-x86_64.AppImage".to_string(),
                browser_download_url: "https://example.com/linux.AppImage".to_string(),
                digest: None,
                size: 8_000_000,
            },
            GitHubReleaseAsset {
                name: "iphone-mirror_0.5.1_amd64.deb".to_string(),
                browser_download_url: "https://example.com/linux.deb".to_string(),
                digest: None,
                size: 5_000_000,
            },
            GitHubReleaseAsset {
                name: "iphone-mirror-0.5.1-1.x86_64.rpm".to_string(),
                browser_download_url: "https://example.com/linux.rpm".to_string(),
                digest: None,
                size: 5_400_000,
            },
            GitHubReleaseAsset {
                name: "SHA256SUMS-linux-x86_64.txt".to_string(),
                browser_download_url: "https://example.com/SHA256SUMS-linux-x86_64.txt".to_string(),
                digest: None,
                size: 405,
            },
        ]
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
    fn parse_sha256sums_handles_standard_and_binary_prefixes() {
        let sum_a = "1".repeat(64);
        let sum_b = "aB".repeat(32);
        let content = format!(
            "# comment\n{sum_a}  iPhone-Mirror-v0.5.1-linux-x86_64.tar.gz\n{sum_b} *./dist/iphone-mirror_0.5.1_amd64.deb\n"
        );
        let parsed = parse_sha256sums(&content);
        assert_eq!(
            parsed.get("iPhone-Mirror-v0.5.1-linux-x86_64.tar.gz"),
            Some(&sum_a)
        );
        assert_eq!(
            parsed.get("iphone-mirror_0.5.1_amd64.deb"),
            Some(&"ab".repeat(32))
        );
    }

    #[test]
    fn verify_sha256_accepts_valid_and_rejects_mismatch_or_missing() {
        let payload = b"hello iphone mirror";
        let actual = sha256_hex_bytes(payload);
        let asset_with_digest = GitHubReleaseAsset {
            name: "test.tar.gz".to_string(),
            browser_download_url: String::new(),
            digest: Some(format!("sha256:{actual}")),
            size: payload.len() as u64,
        };
        assert!(verify_sha256_against_sources(&actual, &asset_with_digest, None).is_ok());

        let sums = format!("{actual}  test.tar.gz\n");
        assert!(verify_sha256_against_sources(&actual, &asset_with_digest, Some(&sums)).is_ok());

        let bad_sums = format!("{}  test.tar.gz\n", "0".repeat(64));
        assert!(
            verify_sha256_against_sources(&actual, &asset_with_digest, Some(&bad_sums)).is_err()
        );

        let no_checksum_asset = GitHubReleaseAsset {
            digest: None,
            ..asset_with_digest
        };
        assert!(verify_sha256_against_sources(&actual, &no_checksum_asset, None).is_err());
    }

    #[test]
    fn select_linux_assets_picks_correct_package_for_install_kind() {
        let assets = sample_assets();

        let tar = select_linux_assets(
            &assets,
            &LinuxUpdatePackageKind::TarballBinary {
                target_exe: PathBuf::from("/home/ar/.local/bin/iphone-mirror"),
            },
            "x86_64",
        )
        .unwrap();
        assert_eq!(tar.0.name, "iPhone-Mirror-v0.5.1-linux-x86_64.tar.gz");
        assert_eq!(tar.1.unwrap().name, "SHA256SUMS-linux-x86_64.txt");

        let appimg = select_linux_assets(
            &assets,
            &LinuxUpdatePackageKind::AppImage {
                path: PathBuf::from("/tmp/app.AppImage"),
            },
            "x86_64",
        )
        .unwrap();
        assert_eq!(appimg.0.name, "iPhone-Mirror-v0.5.1-x86_64.AppImage");

        let deb = select_linux_assets(
            &assets,
            &LinuxUpdatePackageKind::DebPackage {
                target_exe: PathBuf::from("/usr/bin/iphone-mirror"),
            },
            "x86_64",
        )
        .unwrap();
        assert_eq!(deb.0.name, "iphone-mirror_0.5.1_amd64.deb");

        let rpm = select_linux_assets(
            &assets,
            &LinuxUpdatePackageKind::RpmPackage {
                target_exe: PathBuf::from("/usr/bin/iphone-mirror"),
            },
            "x86_64",
        )
        .unwrap();
        assert_eq!(rpm.0.name, "iphone-mirror-0.5.1-1.x86_64.rpm");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn atomic_replace_and_find_file_work_on_nested_layout() {
        use std::os::unix::fs::PermissionsExt;

        let root =
            env::temp_dir().join(format!("iphone-mirror-updater-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let nested = root.join("extract/iPhone-Mirror-v0.5.2-linux-x86_64");
        fs::create_dir_all(&nested).unwrap();
        let src_bin = nested.join("iphone-mirror");
        fs::write(&src_bin, b"new-binary-bytes").unwrap();

        let dest_bin = root.join("bin/iphone-mirror");
        fs::create_dir_all(dest_bin.parent().unwrap()).unwrap();
        fs::write(&dest_bin, b"old-binary-bytes").unwrap();

        let found =
            linux_install::find_file_recursive(&root.join("extract"), "iphone-mirror", 2).unwrap();
        assert_eq!(found, src_bin);

        linux_install::atomic_replace_executable(&found, &dest_bin).unwrap();
        assert_eq!(fs::read(&dest_bin).unwrap(), b"new-binary-bytes");
        let mode = fs::metadata(&dest_bin).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);

        let _ = fs::remove_dir_all(&root);
    }
}
