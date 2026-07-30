use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use tracing::{info, warn};

mod settings;

use settings::{read_flag, read_int, write_flag, write_int};

/// Default for `general.prevent_sleep`: on. The app exists to be reachable
/// remotely, and a sleeping Mac silently drops pushed IM events.
pub const DEFAULT_PREVENT_SLEEP: bool = true;

/// Default for `general.log_to_file`: on. When something goes wrong remotely the
/// log is the only evidence, and it is worthless if it was not being written.
pub const DEFAULT_LOG_TO_FILE: bool = true;

#[derive(Debug, Deserialize, Default, Clone)]
pub struct AppConfig {
    pub general: Option<GeneralConfig>,
    pub platforms: HashMap<String, PlatformConfig>,
    pub agents: HashMap<String, AgentConfig>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct GeneralConfig {
    pub hook_port: Option<u16>,
    #[serde(default)]
    pub sounds: SoundConfig,
}

#[derive(Debug, Deserialize, Clone)]
pub struct SoundConfig {
    #[serde(default = "default_idle_sound")]
    pub idle: String,
    #[serde(default = "default_permission_sound")]
    pub permission: String,
}

fn default_idle_sound() -> String { "Glass".to_string() }
fn default_permission_sound() -> String { "Hero".to_string() }

impl Default for SoundConfig {
    fn default() -> Self {
        Self {
            idle: default_idle_sound(),
            permission: default_permission_sound(),
        }
    }
}

#[derive(Debug, Deserialize, Clone)]
#[serde(tag = "type")]
pub enum PlatformConfig {
    #[serde(rename = "feishu")]
    Feishu {
        app_id: String,
        app_secret: String,
        chat_id: String,
    },
    #[serde(rename = "telegram")]
    Telegram {
        bot_token: String,
        chat_id: String,
    },
}

impl PlatformConfig {
    pub fn chat_id(&self) -> &str {
        match self {
            PlatformConfig::Feishu { chat_id, .. } => chat_id,
            PlatformConfig::Telegram { chat_id, .. } => chat_id,
        }
    }
}

#[derive(Debug, Deserialize, Clone)]
pub struct AgentConfig {
    pub platforms: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConfigInfo {
    pub hook_port: u16,
    pub platform_count: usize,
}

impl AppConfig {
    pub fn hook_port(&self) -> u16 {
        self.general.as_ref().and_then(|g| g.hook_port).unwrap_or(23399)
    }

    pub fn to_info(&self) -> ConfigInfo {
        ConfigInfo {
            hook_port: self.hook_port(),
            platform_count: self.platforms.len(),
        }
    }

    pub fn platforms_for_agent(&self, agent_id: &str) -> Vec<&str> {
        self.agents.get(agent_id)
            .map(|a| a.platforms.iter().map(|s| s.as_str()).collect())
            .unwrap_or_default()
    }
}

fn config_path() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|d| d.home_dir().join(".cc-remote").join("config.toml"))
}

/// Whether to hold the prevent-sleep assertion, per the persisted config.
pub fn prevent_sleep() -> bool {
    read_persisted("prevent_sleep", DEFAULT_PREVENT_SLEEP)
}

/// Persist the prevent-sleep preference.
pub fn set_prevent_sleep(enabled: bool) -> Result<(), String> {
    write_persisted("prevent_sleep", enabled)
}

/// Whether to persist logs to `~/.cc-remote/logs`, per the persisted config.
pub fn log_to_file() -> bool {
    read_persisted("log_to_file", DEFAULT_LOG_TO_FILE)
}

/// Persist the log-to-file preference.
pub fn set_log_to_file(enabled: bool) -> Result<(), String> {
    write_persisted("log_to_file", enabled)
}

/// The persisted clarification/permission timeout, clamped to the range the
/// hook ceiling allows.
pub fn clarify_timeout_secs() -> u64 {
    match config_path() {
        Some(p) => read_int(
            &p,
            "clarify_timeout_secs",
            crate::clarify_timeout::DEFAULT_SECS,
            crate::clarify_timeout::MIN_SECS,
            crate::clarify_timeout::MAX_SECS,
        ),
        None => crate::clarify_timeout::DEFAULT_SECS,
    }
}

/// Persist the clarification/permission timeout.
pub fn set_clarify_timeout_secs(secs: u64) -> Result<(), String> {
    let path = config_path().ok_or("cannot determine home directory")?;
    write_int(&path, "clarify_timeout_secs", secs)
}

fn read_persisted(key: &str, default: bool) -> bool {
    match config_path() {
        Some(p) => read_flag(&p, key, default),
        None => default,
    }
}

fn write_persisted(key: &str, enabled: bool) -> Result<(), String> {
    let path = config_path().ok_or("cannot determine home directory")?;
    write_flag(&path, key, enabled)
}

pub fn config_path_string() -> String {
    config_path()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default()
}

pub fn load() -> AppConfig {
    let path = match config_path() {
        Some(p) => p,
        None => {
            warn!("Cannot determine home directory, using default config");
            return AppConfig::default();
        }
    };

    if !path.exists() {
        info!("Config file not found at {:?}, using defaults", path);
        return AppConfig::default();
    }

    let content = match std::fs::read_to_string(&path) {
        Ok(c) => c,
        Err(e) => {
            warn!("Failed to read config {:?}: {}", path, e);
            return AppConfig::default();
        }
    };

    match toml::from_str::<AppConfig>(&content) {
        Ok(config) => {
            info!("Loaded config from {:?}: {} platforms, {} agents",
                path, config.platforms.len(), config.agents.len());
            config
        }
        Err(e) => {
            warn!("Failed to parse config {:?}: {}", path, e);
            AppConfig::default()
        }
    }
}
