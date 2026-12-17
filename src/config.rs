//! Configuration: env vars and/or ~/.config/sine/config.json.
//! Precedence: CLI flag > env var > config file > default.

use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct Config {
    pub kef_ip: String,
    pub jf_url: String,
    pub jf_key: String,
    pub jf_lan_url: String,
}

fn config_path() -> PathBuf {
    if let Ok(p) = std::env::var("SINE_CONFIG") {
        return PathBuf::from(p);
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".config/sine/config.json");
    }
    PathBuf::from("/etc/sine/config.json")
}

impl Config {
    /// Load config, applying optional CLI/env overrides.
    pub fn load(
        cli_kef_ip: Option<String>,
        cli_jf_url: Option<String>,
        cli_jf_key: Option<String>,
    ) -> Config {
        let file: serde_json::Value = std::fs::read_to_string(config_path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(serde_json::Value::Null);

        let file_str = |k: &str| -> Option<String> {
            file.get(k).and_then(|v| v.as_str()).map(|s| s.to_string())
        };
        let env = |k: &str| -> Option<String> {
            std::env::var(k).ok().filter(|s| !s.is_empty())
        };

        Config {
            kef_ip: cli_kef_ip
                .or_else(|| env("KEF_IP"))
                .or_else(|| file_str("kef_ip"))
                .unwrap_or_default(),
            jf_url: cli_jf_url
                .or_else(|| env("JELLYFIN_URL"))
                .or_else(|| file_str("jellyfin_url"))
                .unwrap_or_default(),
            jf_key: cli_jf_key
                .or_else(|| env("JELLYFIN_API_KEY"))
                .or_else(|| file_str("jellyfin_api_key"))
                .unwrap_or_default(),
            jf_lan_url: env("JELLYFIN_LAN_URL")
                .or_else(|| file_str("jellyfin_lan_url"))
                .unwrap_or_default(),
        }
    }
}