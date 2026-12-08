use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

pub const APP_NAME: &str = "Relay";
pub const PROXY_HOST: &str = "127.0.0.1";
pub const PROXY_PORT: u16 = 11893;
pub const TUNNEL_PORT: u16 = 11894;
pub const GAME_CONTROL_PORT: u16 = 11895;
pub const GAME_SOCKS_SHIM_PORT: u16 = 11896;
pub const GAME_TUNNEL_PORT: u16 = 11897;

pub const DEFAULT_FORCE_DOMAINS: &[&str] = &[
    "discord.com",
    "discordapp.com",
    "discordapp.net",
    "discord.gg",
    "discord.media",
    "discordcdn.com",
    "roblox.com",
    "rbxcdn.com",
    "rbx.com",
    "wattpad.com",
    "pastebin.com",
    "imgur.com",
];

pub const DEFAULT_GAME_APPS: &[&str] = &[
    "RobloxPlayerBeta.exe",
    "RobloxPlayerLauncher.exe",
    "RobloxStudioBeta.exe",
    "Discord.exe",
    "DiscordPTB.exe",
    "DiscordCanary.exe",
    "steam.exe",
    "steamwebhelper.exe",
    "EpicGamesLauncher.exe",
];

pub const STRICT_DIRECT_DOMAINS: &[&str] = &[
    "google.com",
    "googleapis.com",
    "gstatic.com",
    "googleusercontent.com",
    "youtube.com",
    "ytimg.com",
    "googlevideo.com",
    "microsoft.com",
    "windowsupdate.com",
    "live.com",
    "office.com",
    "apple.com",
    "icloud.com",
    "cloudflare.com",
    "github.com",
    "githubusercontent.com",
    "turkiye.gov.tr",
    "gov.tr",
    "edu.tr",
];

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Hash)]
#[serde(rename_all = "lowercase")]
pub enum NetworkMode {
    Auto,
    Strict,
    Fast,
    Compat,
}

impl Default for NetworkMode {
    fn default() -> Self {
        Self::Auto
    }
}

impl NetworkMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Strict => "strict",
            Self::Fast => "fast",
            Self::Compat => "compat",
        }
    }

    /// Parses mode strings including one-time migration of legacy v2 ISP aliases.
    pub fn parse_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "strict" | "eduroam" | "campus" | "corporate" => Self::Strict,
            "fast" | "turknet" | "fiber" => Self::Fast,
            "compat" | "compatibility" | "tls" => Self::Compat,
            _ => Self::Auto,
        }
    }

    pub fn preset(self) -> ModePreset {
        match self {
            Self::Auto => ModePreset {
                delay_ms: 0,
                race_delay_ms: 140,
                prefer_tls_records: false,
                race_both: true,
            },
            Self::Strict => ModePreset {
                delay_ms: 2,
                race_delay_ms: 100,
                prefer_tls_records: true,
                race_both: true,
            },
            Self::Fast => ModePreset {
                delay_ms: 0,
                race_delay_ms: 180,
                prefer_tls_records: false,
                race_both: false,
            },
            Self::Compat => ModePreset {
                delay_ms: 4,
                race_delay_ms: 220,
                prefer_tls_records: true,
                race_both: false,
            },
        }
    }
}

impl<'de> Deserialize<'de> for NetworkMode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer).unwrap_or_default();
        Ok(Self::parse_lossy(&s))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModePreset {
    pub delay_ms: u64,
    pub race_delay_ms: u64,
    pub prefer_tls_records: bool,
    pub race_both: bool,
}

fn default_true() -> bool {
    true
}
fn default_port() -> u16 {
    PROXY_PORT
}
fn default_language() -> String {
    "tr".to_string()
}
fn default_theme() -> String {
    "light".to_string()
}
fn default_force_domains() -> Vec<String> {
    DEFAULT_FORCE_DOMAINS.iter().map(|s| (*s).to_string()).collect()
}
fn default_game_apps() -> Vec<String> {
    DEFAULT_GAME_APPS.iter().map(|s| (*s).to_string()).collect()
}

/// 100% backward-compatible with Relay v2 `%LOCALAPPDATA%\Relay\config.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppConfig {
    #[serde(default)]
    pub mode: NetworkMode,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "default_true")]
    pub doh_enabled: bool,
    #[serde(default)]
    pub auto_connect: bool,
    #[serde(default)]
    pub start_with_windows: bool,
    #[serde(default = "default_true")]
    pub animations: bool,
    #[serde(default)]
    pub bypass_domains: Vec<String>,
    #[serde(default = "default_force_domains")]
    pub force_fragment_domains: Vec<String>,
    #[serde(default)]
    pub game_mode_enabled: bool,
    #[serde(default = "default_game_apps")]
    pub game_apps: Vec<String>,
    // Relay v3 additions (defaulted cleanly for v2 configs)
    #[serde(default = "default_language")]
    pub language: String,
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default = "default_true")]
    pub ipv6_happy_eyeballs: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            mode: NetworkMode::Auto,
            port: PROXY_PORT,
            doh_enabled: true,
            auto_connect: false,
            start_with_windows: false,
            animations: true,
            bypass_domains: Vec::new(),
            force_fragment_domains: default_force_domains(),
            game_mode_enabled: false,
            game_apps: default_game_apps(),
            language: default_language(),
            theme: default_theme(),
            ipv6_happy_eyeballs: true,
        }
    }
}

impl AppConfig {
    /// Normalizes port (migrating legacy 11888..11892 ports) and deduplicates domain/app lists.
    pub fn normalize(&mut self) {
        if (11888..=11892).contains(&self.port) || self.port == 0 {
            self.port = PROXY_PORT;
        }
        self.bypass_domains = normalize_domains(&self.bypass_domains);
        self.force_fragment_domains = normalize_domains(&self.force_fragment_domains);
        if self.force_fragment_domains.is_empty() {
            self.force_fragment_domains = default_force_domains();
        }
        self.game_apps = normalize_app_names(&self.game_apps);
        if self.language != "en" && self.language != "tr" {
            self.language = "tr".to_string();
        }
        if self.theme != "dark" && self.theme != "light" {
            self.theme = "light".to_string();
        }
    }
}

pub fn normalize_domain(raw: &str) -> Option<String> {
    let mut s = raw.trim().to_ascii_lowercase();
    if let Some(rest) = s.strip_prefix("https://") {
        s = rest.to_string();
    } else if let Some(rest) = s.strip_prefix("http://") {
        s = rest.to_string();
    }
    if let Some((host, _)) = s.split_once('/') {
        s = host.to_string();
    }
    if let Some((host, _)) = s.split_once(':') {
        s = host.to_string();
    }
    let s = s.trim_matches('.').trim_start_matches("*.").to_string();
    if s.is_empty() || !s.contains('.') || s.contains(' ') {
        return None;
    }
    Some(s)
}

pub fn normalize_domains(items: &[String]) -> Vec<String> {
    let set: BTreeSet<String> = items.iter().filter_map(|d| normalize_domain(d)).collect();
    set.into_iter().collect()
}

pub fn normalize_app_names(items: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in items {
        let name = Path::new(item.trim())
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if name.is_empty() {
            continue;
        }
        let key = name.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(name);
        }
    }
    out
}

pub fn default_data_dir() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        if !local.trim().is_empty() {
            return PathBuf::from(local).join(APP_NAME);
        }
    }
    if let Ok(home) = std::env::var("USERPROFILE") {
        return PathBuf::from(home).join(".relay");
    }
    PathBuf::from(".relay")
}

#[derive(Debug, Clone)]
pub struct ConfigStore {
    path: PathBuf,
}

impl ConfigStore {
    pub fn new(data_dir: impl AsRef<Path>) -> Self {
        Self {
            path: data_dir.as_ref().join("config.json"),
        }
    }

    pub fn default_store() -> Self {
        Self::new(default_data_dir())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> AppConfig {
        let Ok(raw) = fs::read_to_string(&self.path) else {
            return AppConfig::default();
        };
        let mut cfg: AppConfig = serde_json::from_str(&raw).unwrap_or_default();
        cfg.normalize();
        cfg
    }

    pub fn save(&self, cfg: &AppConfig) -> Result<(), ConfigError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut normalized = cfg.clone();
        normalized.normalize();
        let json = serde_json::to_string_pretty(&normalized)?;
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, json)?;
        fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_v2_config_deserializes_and_migrates() {
        let v2_json = r#"{
            "mode": "eduroam",
            "port": 11890,
            "doh_enabled": true,
            "bypass_domains": ["https://Example.COM/foo", "bank.com"],
            "force_fragment_domains": ["discord.com"]
        }"#;
        let mut cfg: AppConfig = serde_json::from_str(v2_json).unwrap();
        cfg.normalize();
        assert_eq!(cfg.mode, NetworkMode::Strict);
        assert_eq!(cfg.port, PROXY_PORT);
        assert_eq!(cfg.bypass_domains, vec!["bank.com", "example.com"]);
        assert_eq!(cfg.language, "tr");
        assert_eq!(cfg.theme, "light");
        assert!(cfg.ipv6_happy_eyeballs);
    }

    #[test]
    fn atomic_store_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConfigStore::new(dir.path());
        let mut cfg = AppConfig::default();
        cfg.mode = NetworkMode::Fast;
        cfg.theme = "dark".to_string();
        cfg.bypass_domains = vec!["mybank.com.tr".to_string()];
        store.save(&cfg).unwrap();
        let loaded = store.load();
        assert_eq!(loaded.mode, NetworkMode::Fast);
        assert_eq!(loaded.theme, "dark");
        assert_eq!(loaded.bypass_domains, vec!["mybank.com.tr"]);
    }
}
