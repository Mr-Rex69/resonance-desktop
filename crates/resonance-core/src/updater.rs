use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::Client;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::config::state_dir;

pub const UPDATE_REPO: &str = "Mr-Rex69/resonance-desktop";
pub const RELEASES_PAGE: &str = "https://github.com/Mr-Rex69/resonance-desktop/releases/latest";
const LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/Mr-Rex69/resonance-desktop/releases/latest";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallKind {
    AppImage,
    LinuxTarball,
    WindowsExe,
    MacDmg,
}

impl InstallKind {
    pub fn current() -> Self {
        #[cfg(target_os = "windows")]
        {
            Self::WindowsExe
        }
        #[cfg(target_os = "macos")]
        {
            Self::MacDmg
        }
        #[cfg(target_os = "linux")]
        {
            if std::env::var_os("APPIMAGE").is_some_and(|v| !v.is_empty()) {
                Self::AppImage
            } else {
                Self::LinuxTarball
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub url: String,
    pub size: Option<u64>,
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    pub version: String,
    pub notes: Option<String>,
    pub release_url: String,
    pub asset: Option<ReleaseAsset>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum UpdateState {
    Idle,
    Checking,
    UpToDate,
    Available(UpdateInfo),
    Downloading { version: String, fraction: f32 },
    Ready { version: String, path: PathBuf },
    Failed(String),
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    html_url: Option<String>,
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    size: Option<u64>,
    digest: Option<String>,
}

pub fn updates_dir() -> PathBuf {
    state_dir().join("updates")
}

pub fn clear_updates_dir() {
    let dir = updates_dir();
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let _ = fs::remove_file(entry.path()).or_else(|_| fs::remove_dir_all(entry.path()));
        }
    }
}

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

pub fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_semver(current), parse_semver(latest)) {
        (Some(c), Some(l)) => l > c,
        _ => false,
    }
}

pub fn parse_sha256_digest(digest: Option<&str>) -> Option<String> {
    let raw = digest?.trim();
    let hex = raw
        .strip_prefix("sha256:")
        .or_else(|| raw.strip_prefix("SHA256:"))?;
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex.to_ascii_lowercase())
    } else {
        None
    }
}

fn pick_asset(
    assets: &[GithubAsset],
    kind: InstallKind,
    arch: &str,
) -> Option<ReleaseAsset> {
    let is_arm = matches!(arch, "aarch64" | "arm64");
    assets.iter().find_map(|a| {
        let lower = a.name.to_ascii_lowercase();
        let matches = match kind {
            InstallKind::AppImage => lower.ends_with(".appimage") && lower.contains("linux"),
            InstallKind::LinuxTarball => lower.ends_with(".tar.gz") && lower.contains("linux"),
            InstallKind::WindowsExe => lower.ends_with(".exe") && lower.contains("windows"),
            InstallKind::MacDmg => {
                lower.ends_with(".dmg")
                    && lower.contains("macos")
                    && if is_arm {
                        lower.contains("arm64") || lower.contains("aarch64")
                    } else {
                        lower.contains("x64") || lower.contains("x86_64")
                    }
            }
        };
        matches.then(|| ReleaseAsset {
            name: a.name.clone(),
            url: a.browser_download_url.clone(),
            size: a.size,
            sha256: parse_sha256_digest(a.digest.as_deref()),
        })
    })
}

fn build_client() -> Result<Client> {
    Client::builder()
        .user_agent(concat!("resonance-desktop/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(30))
        .build()
        .context("failed to build HTTP client")
}

pub async fn check_for_update() -> Result<Option<UpdateInfo>> {
    let client = build_client()?;
    let resp = client
        .get(LATEST_RELEASE_API)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .await
        .context("failed to reach GitHub releases")?;

    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        // No releases published yet.
        return Ok(None);
    }
    if !resp.status().is_success() {
        bail!("GitHub returned HTTP {}", resp.status().as_u16());
    }

    let release: GithubRelease = resp
        .json()
        .await
        .context("invalid GitHub release response")?;
    if release.draft || release.prerelease {
        return Ok(None);
    }
    if !is_newer_version(current_version(), &release.tag_name) {
        return Ok(None);
    }

    let clean_version = release
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();
    let asset = pick_asset(&release.assets, InstallKind::current(), std::env::consts::ARCH);
    let notes = release
        .body
        .filter(|b| !b.trim().is_empty())
        .map(|b| b.trim().to_string());

    Ok(Some(UpdateInfo {
        version: clean_version,
        notes,
        release_url: release.html_url.unwrap_or_else(|| RELEASES_PAGE.to_string()),
        asset,
    }))
}

pub async fn download_update(
    asset: &ReleaseAsset,
    mut on_progress: impl FnMut(f32),
) -> Result<PathBuf> {
    let dir = updates_dir();
    fs::create_dir_all(&dir)
        .with_context(|| format!("failed to create updates dir {}", dir.display()))?;
    let target = dir.join(&asset.name);
    let partial = dir.join(format!("{}.part", asset.name));

    let client = Client::builder()
        .user_agent(concat!("resonance-desktop/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .build()
        .context("failed to build download client")?;

    let mut resp = client
        .get(&asset.url)
        .send()
        .await
        .context("failed to download update")?;
    if !resp.status().is_success() {
        bail!("Download failed (HTTP {})", resp.status().as_u16());
    }

    let total = asset.size.or_else(|| resp.content_length());
    let mut file = File::create(&partial)
        .with_context(|| format!("failed to create {}", partial.display()))?;
    let mut hasher = Sha256::new();
    let mut written: u64 = 0;
    let mut last_pct: f32 = -1.0;

    while let Some(chunk) = resp.chunk().await.context("download interrupted")? {
        hasher.update(&chunk);
        file.write_all(&chunk)
            .with_context(|| format!("failed to write {}", partial.display()))?;
        written += chunk.len() as u64;
        if let Some(total) = total
            && total > 0
        {
            let frac = (written as f32 / total as f32).clamp(0.0, 1.0);
            if (frac - last_pct).abs() >= 0.02 || frac >= 1.0 {
                last_pct = frac;
                on_progress(frac);
            }
        }
    }
    file.flush()?;
    drop(file);

    if let Some(expected_size) = asset.size
        && written != expected_size
    {
        let _ = fs::remove_file(&partial);
        bail!("Downloaded file is incomplete ({written} / {expected_size} bytes)");
    }

    if let Some(ref expected_hex) = asset.sha256 {
        let actual_hex = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        if actual_hex != *expected_hex {
            let _ = fs::remove_file(&partial);
            bail!("Downloaded file failed SHA-256 verification");
        }
    }

    let _ = fs::remove_file(&target);
    fs::rename(&partial, &target)
        .with_context(|| format!("failed to finalize {}", target.display()))?;
    Ok(target)
}

/// Applies a downloaded update file and spawns the updated app if supported on this platform.
/// Returns `Ok(true)` when the caller should exit so the updated binary takes over.
pub fn apply_update(downloaded: &Path) -> Result<bool> {
    match InstallKind::current() {
        InstallKind::AppImage => {
            #[cfg(target_os = "linux")]
            {
                let current_appimage = std::env::var_os("APPIMAGE")
                    .map(PathBuf::from)
                    .context("APPIMAGE environment variable not set")?;
                let staged = current_appimage.with_extension("appimage.update");
                fs::copy(downloaded, &staged)
                    .with_context(|| format!("failed to stage {}", staged.display()))?;
                set_executable(&staged)?;
                fs::rename(&staged, &current_appimage)
                    .with_context(|| format!("failed to replace {}", current_appimage.display()))?;
                spawn_detached(&current_appimage)?;
                return Ok(true);
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = downloaded;
                bail!("AppImage updates are only supported on Linux")
            }
        }
        InstallKind::LinuxTarball => {
            #[cfg(target_os = "linux")]
            {
                let extract_dir = updates_dir().join("extracted");
                let _ = fs::remove_dir_all(&extract_dir);
                fs::create_dir_all(&extract_dir)?;
                let status = Command::new("tar")
                    .arg("-xzf")
                    .arg(downloaded)
                    .arg("-C")
                    .arg(&extract_dir)
                    .status()
                    .context("failed to run tar")?;
                if !status.success() {
                    bail!("Failed to extract update archive");
                }
                let new_bin = extract_dir.join("resonance-desktop");
                if !new_bin.exists() {
                    bail!("Update archive did not contain resonance-desktop binary");
                }
                let current_exe = std::env::current_exe()?;
                let staged = current_exe.with_extension("update");
                fs::copy(&new_bin, &staged)
                    .with_context(|| format!("failed to stage {}", staged.display()))?;
                set_executable(&staged)?;
                fs::rename(&staged, &current_exe)
                    .with_context(|| format!("failed to replace {}", current_exe.display()))?;
                spawn_detached(&current_exe)?;
                return Ok(true);
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = downloaded;
                bail!("Tarball updates are only supported on Linux")
            }
        }
        InstallKind::WindowsExe => {
            #[cfg(target_os = "windows")]
            {
                let current_exe = std::env::current_exe()?;
                let script_path = updates_dir().join("apply_update.cmd");
                let script = format!(
                    "@echo off\r\n\
                     timeout /t 2 /nobreak >nul\r\n\
                     move /y \"{src}\" \"{dst}\" >nul\r\n\
                     start \"\" \"{dst}\"\r\n\
                     del \"%~f0\" >nul 2>&1\r\n",
                    src = downloaded.display(),
                    dst = current_exe.display()
                );
                fs::write(&script_path, script)?;
                Command::new("cmd")
                    .args(["/C", "start", "", "/min"])
                    .arg(&script_path)
                    .spawn()
                    .context("failed to launch update helper")?;
                return Ok(true);
            }
            #[cfg(not(target_os = "windows"))]
            {
                let _ = downloaded;
                bail!("Windows EXE updates are only supported on Windows")
            }
        }
        InstallKind::MacDmg => {
            #[cfg(target_os = "macos")]
            {
                Command::new("open")
                    .arg(downloaded)
                    .spawn()
                    .context("failed to open downloaded DMG")?;
                return Ok(false);
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = downloaded;
                bail!("DMG updates are only supported on macOS")
            }
        }
    }
}

pub fn open_url(url: &str) {
    #[cfg(target_os = "linux")]
    let _ = Command::new("xdg-open").arg(url).spawn();
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg(url).spawn();
    #[cfg(target_os = "windows")]
    let _ = Command::new("cmd").args(["/C", "start", "", url]).spawn();
}

#[cfg(unix)]
fn set_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
        .with_context(|| format!("failed to chmod +x {}", path.display()))
}

#[cfg(unix)]
fn spawn_detached(exe: &Path) -> Result<()> {
    let mut cmd = Command::new(exe);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // Clear inherited AppImage mount vars so a replaced AppImage mounts fresh.
    cmd.env_remove("APPDIR").env_remove("ARGV0");
    cmd.spawn()
        .with_context(|| format!("failed to relaunch {}", exe.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_works() {
        assert!(is_newer_version("0.1.0", "v0.1.1"));
        assert!(is_newer_version("0.1.0", "v0.2"));
        assert!(is_newer_version("0.9.9", "1.0.0"));
        assert!(!is_newer_version("0.1.0", "v0.1.0"));
        assert!(!is_newer_version("0.2.0", "v0.1.9"));
        assert!(!is_newer_version("0.1.0", "invalid"));
    }

    #[test]
    fn parses_sha256_digest() {
        let hex = "a98922d35e298c133b9a8596e25e763b87899a30297bf8b55605c4a184251f0d";
        assert_eq!(
            parse_sha256_digest(Some(&format!("sha256:{hex}"))).as_deref(),
            Some(hex)
        );
        assert_eq!(parse_sha256_digest(Some("md5:1234")), None);
        assert_eq!(parse_sha256_digest(None), None);
    }

    #[test]
    fn picks_matching_platform_asset() {
        let assets = vec![
            GithubAsset {
                name: "resonance-desktop-0.2.0-linux-x86_64.tar.gz".into(),
                browser_download_url: "https://example/lin.tar.gz".into(),
                size: Some(100),
                digest: None,
            },
            GithubAsset {
                name: "resonance-desktop-0.2.0-linux-x86_64.AppImage".into(),
                browser_download_url: "https://example/lin.AppImage".into(),
                size: Some(200),
                digest: None,
            },
            GithubAsset {
                name: "resonance-desktop-0.2.0-windows-x86_64.exe".into(),
                browser_download_url: "https://example/win.exe".into(),
                size: Some(300),
                digest: None,
            },
            GithubAsset {
                name: "resonance-desktop-0.2.0-macos-arm64.dmg".into(),
                browser_download_url: "https://example/mac-arm.dmg".into(),
                size: Some(400),
                digest: None,
            },
        ];
        assert_eq!(
            pick_asset(&assets, InstallKind::AppImage, "x86_64")
                .unwrap()
                .name,
            "resonance-desktop-0.2.0-linux-x86_64.AppImage"
        );
        assert_eq!(
            pick_asset(&assets, InstallKind::LinuxTarball, "x86_64")
                .unwrap()
                .name,
            "resonance-desktop-0.2.0-linux-x86_64.tar.gz"
        );
        assert_eq!(
            pick_asset(&assets, InstallKind::WindowsExe, "x86_64")
                .unwrap()
                .name,
            "resonance-desktop-0.2.0-windows-x86_64.exe"
        );
        assert_eq!(
            pick_asset(&assets, InstallKind::MacDmg, "aarch64")
                .unwrap()
                .name,
            "resonance-desktop-0.2.0-macos-arm64.dmg"
        );
    }
}
