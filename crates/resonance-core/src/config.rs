use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DEFAULT_BASE_URL: &str = "https://resonance.env.pm";
pub const DISCORD_APP_ID: &str = "1342720574794764409";
pub const SERVICE_NAME: &str = "resonance-desktop";

pub const DEFAULT_DOMAINS: &[&str] = &[
    "music.youtube.com",
    "open.spotify.com",
    "play.spotify.com",
    "listen.tidal.com",
    "music.apple.com",
];

pub fn default_domains() -> Vec<String> {
    DEFAULT_DOMAINS.iter().map(|s| (*s).to_string()).collect()
}

fn default_true() -> bool {
    true
}

fn default_base_url() -> String {
    DEFAULT_BASE_URL.to_string()
}

fn default_discord_app_id() -> String {
    DISCORD_APP_ID.to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Config {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default = "default_base_url")]
    pub base_url: String,
    #[serde(default = "default_discord_app_id")]
    pub discord_app_id: String,
    #[serde(default = "default_true")]
    pub discord_enabled: bool,
    #[serde(default)]
    pub allowed_players: Vec<String>,
    #[serde(default = "default_domains")]
    pub allowed_domains: Vec<String>,
    #[serde(default = "default_true")]
    pub share_now_playing: bool,
    #[serde(default)]
    pub launch_at_login: bool,
    #[serde(default = "default_true")]
    pub minimize_to_tray: bool,
    #[serde(default)]
    pub mini_mode: bool,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            username: None,
            base_url: default_base_url(),
            discord_app_id: default_discord_app_id(),
            discord_enabled: true,
            allowed_players: Vec::new(),
            allowed_domains: default_domains(),
            share_now_playing: true,
            launch_at_login: false,
            minimize_to_tray: true,
            mini_mode: false,
            extra: BTreeMap::new(),
        }
    }
}

impl Config {
    pub fn effective_base_url(&self) -> &str {
        let trimmed = self.base_url.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            DEFAULT_BASE_URL
        } else {
            trimmed
        }
    }

    pub fn effective_discord_app_id(&self) -> &str {
        let trimmed = self.discord_app_id.trim();
        if trimmed.is_empty() {
            DISCORD_APP_ID
        } else {
            trimmed
        }
    }
}

pub fn config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(SERVICE_NAME)
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

pub fn state_dir() -> PathBuf {
    dirs::state_dir()
        .or_else(dirs::data_local_dir)
        .unwrap_or_else(config_dir)
        .join(SERVICE_NAME)
}

pub fn read_config_from(path: &Path) -> Result<Config> {
    if !path.exists() {
        return Ok(Config::default());
    }
    let raw = fs::read_to_string(path)
        .with_context(|| format!("failed to read config at {}", path.display()))?;
    if raw.trim().is_empty() {
        return Ok(Config::default());
    }
    serde_json::from_str(&raw)
        .with_context(|| format!("failed to parse config JSON at {}", path.display()))
}

pub fn read_config() -> Result<Config> {
    read_config_from(&config_path())
}

pub fn write_config_to(path: &Path, cfg: &Config) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create config dir {}", parent.display()))?;
    }
    let mut json = serde_json::to_string_pretty(cfg)?;
    json.push('\n');
    fs::write(path, json)
        .with_context(|| format!("failed to write config at {}", path.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("failed to chmod 0600 on {}", path.display()))?;
    }
    Ok(())
}

pub fn write_config(cfg: &Config) -> Result<()> {
    write_config_to(&config_path(), cfg)
}

pub fn normalize_domain(raw: &str) -> Result<String> {
    let normalized = raw.trim().to_ascii_lowercase();
    if normalized == "*" {
        return Ok("*".to_string());
    }
    let normalized = normalized.trim_end_matches('.');
    if normalized.is_empty() || normalized.contains("://") || normalized.contains('/') {
        bail!("Enter a hostname only, without https:// or a path.");
    }
    Ok(normalized.to_string())
}

pub fn normalize_base_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok(DEFAULT_BASE_URL.to_string());
    }
    let parsed = url::Url::parse(trimmed).context("Enter a valid http:// or https:// URL.")?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        bail!("Base URL must start with http:// or https://.");
    }
    Ok(trimmed.to_string())
}

pub fn sorted_unique(items: impl IntoIterator<Item = String>) -> Vec<String> {
    items.into_iter().collect::<BTreeSet<_>>().into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_path(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "resonance-desktop-cfg-{}-{nanos}-{name}",
            std::process::id()
        ))
    }

    #[test]
    fn defaults_and_roundtrip_preserve_extra_fields() {
        let path = temp_path("config.json");
        let raw = r#"{"username":"ado","custom_flag":42}"#;
        fs::write(&path, raw).unwrap();

        let mut cfg = read_config_from(&path).unwrap();
        assert_eq!(cfg.username.as_deref(), Some("ado"));
        assert!(cfg.share_now_playing);
        assert!(cfg.discord_enabled);
        assert_eq!(cfg.effective_base_url(), DEFAULT_BASE_URL);
        assert_eq!(cfg.effective_discord_app_id(), DISCORD_APP_ID);
        assert_eq!(cfg.allowed_domains.len(), DEFAULT_DOMAINS.len());
        assert_eq!(cfg.extra.get("custom_flag").and_then(|v| v.as_i64()), Some(42));

        cfg.share_now_playing = false;
        cfg.discord_enabled = false;
        write_config_to(&path, &cfg).unwrap();

        let reread = read_config_from(&path).unwrap();
        assert!(!reread.share_now_playing);
        assert!(!reread.discord_enabled);
        assert_eq!(reread.extra.get("custom_flag").and_then(|v| v.as_i64()), Some(42));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn domain_and_url_normalization() {
        assert_eq!(normalize_domain(" Music.YouTube.COM. ").unwrap(), "music.youtube.com");
        assert_eq!(normalize_domain(" * ").unwrap(), "*");
        assert!(normalize_domain("https://music.youtube.com").is_err());
        assert!(normalize_domain("music.youtube.com/watch").is_err());
        assert!(normalize_domain("   ").is_err());

        assert_eq!(normalize_base_url("").unwrap(), DEFAULT_BASE_URL);
        assert_eq!(
            normalize_base_url("https://example.com/").unwrap(),
            "https://example.com"
        );
        assert!(normalize_base_url("ftp://example.com").is_err());
    }
}
