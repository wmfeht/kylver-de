// SPDX-License-Identifier: MIT

use std::env;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, ensure};
use rustix::fs::{Mode, OFlags, open};
use serde::Deserialize;
use serde_json::json;

const MAX_BYTES: u64 = 16 * 1024;
const INVALID: &str = "invalid decisions configuration";

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Config {
    pub enabled: bool,
    pub provider: String,
    pub model: String,
    pub timeout_ms: u64,
    pub send_crop: bool,
    pub max_requests: usize,
    pub api_key_env: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: "gemini".into(),
            model: "gemini-3.5-flash-lite".into(),
            timeout_ms: 5000,
            send_crop: false,
            max_requests: 16,
            api_key_env: "GEMINI_API_KEY".into(),
        }
    }
}

fn config_path() -> Option<PathBuf> {
    let absolute = |name| {
        env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    absolute("XDG_CONFIG_HOME")
        .or_else(|| absolute("HOME").map(|home| home.join(".config")))
        .map(|root| root.join("kylver/decisions.toml"))
}

fn valid_identifier(value: &str, punctuation: &[u8]) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || punctuation.contains(&c))
}

impl Config {
    pub(crate) fn load(path: Option<&Path>) -> Result<Self> {
        let Some(file_path) = path.map(Path::to_owned).or_else(config_path) else {
            return Ok(Self::default());
        };
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK;
        let file = match open(&file_path, flags, Mode::empty()) {
            Ok(fd) => File::from(fd),
            Err(rustix::io::Errno::NOENT) if path.is_none() => return Ok(Self::default()),
            Err(_) => anyhow::bail!(INVALID),
        };
        ensure!(file.metadata().is_ok_and(|m| m.is_file()), INVALID);
        let mut input = String::new();
        let bytes = file
            .take(MAX_BYTES + 1)
            .read_to_string(&mut input)
            .map_err(|_| anyhow!(INVALID))?;
        ensure!(bytes as u64 <= MAX_BYTES, INVALID);
        Self::parse(&input)
    }

    fn parse(input: &str) -> Result<Self> {
        let config: Self = toml::from_str(input).map_err(|_| anyhow!(INVALID))?;
        ensure!(config.provider == "gemini", INVALID);
        ensure!(
            valid_identifier(&config.model, b"-_.")
                && config
                    .model
                    .starts_with(|c: char| c.is_ascii_alphanumeric()),
            INVALID
        );
        ensure!(
            valid_identifier(&config.api_key_env, b"_")
                && !config.api_key_env.starts_with(|c: char| c.is_ascii_digit()),
            INVALID
        );
        ensure!((100..=8000).contains(&config.timeout_ms), INVALID);
        ensure!((1..=128).contains(&config.max_requests), INVALID);
        Ok(config)
    }

    pub(crate) fn api_key(&self) -> Option<String> {
        if !self.enabled {
            return None;
        }
        env::var(&self.api_key_env).ok().filter(|key| {
            (1..=1024).contains(&key.len()) && key.bytes().all(|c| c.is_ascii_graphic())
        })
    }
}

pub(crate) fn check(path: Option<&Path>) -> Result<()> {
    let status = match Config::load(path) {
        Err(_) => "invalid_config",
        Ok(config) if !config.enabled => "disabled",
        Ok(config) if config.api_key().is_none() => "key_unavailable",
        Ok(_) => "ready",
    };
    println!("{}", json!({"ready": status == "ready", "status": status}));
    ensure!(
        matches!(status, "ready" | "disabled"),
        "decisions check failed"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decisions_defaults_disable_network_and_crops() {
        let config = Config::parse("").expect("empty config");
        assert!(!config.enabled);
        assert!(!config.send_crop);
        assert!(config.api_key().is_none());
        assert_eq!(config.provider, "gemini");
        assert_eq!(config.model, "gemini-3.5-flash-lite");
        assert_eq!(config.api_key_env, "GEMINI_API_KEY");
        assert_eq!(config.timeout_ms, 5000);
        assert_eq!(config.max_requests, 16);
    }
}
