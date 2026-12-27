// SPDX-License-Identifier: MIT

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

pub const DEFAULT_PRIMARY_GPU: &str = "auto";
pub const DEFAULT_DORMANT_TEARDOWN_DELAY_MS: u64 = 5000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SecondaryCopyMode {
    #[default]
    Auto,
    ZeroCopy,
    GpuBlit,
    Cpu,
}

impl SecondaryCopyMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::ZeroCopy => "zero-copy",
            Self::GpuBlit => "gpu-blit",
            Self::Cpu => "cpu",
        }
    }
}

impl fmt::Display for SecondaryCopyMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SecondaryCopyMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "zero-copy" => Ok(Self::ZeroCopy),
            "gpu-blit" => Ok(Self::GpuBlit),
            "cpu" => Ok(Self::Cpu),
            other => Err(format!(
                "invalid secondary_copy_mode `{other}` (expected `auto`, `zero-copy`, `gpu-blit`, or `cpu`)"
            )),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct GpuConfig {
    pub primary: String,
    pub devices: Vec<String>,
    pub secondary_copy_mode: SecondaryCopyMode,
    pub allow_dormant_secondary: bool,
    pub dormant_teardown_delay_ms: u64,
}

impl Default for GpuConfig {
    fn default() -> Self {
        Self {
            primary: DEFAULT_PRIMARY_GPU.to_owned(),
            devices: Vec::new(),
            secondary_copy_mode: SecondaryCopyMode::Auto,
            allow_dormant_secondary: true,
            dormant_teardown_delay_ms: DEFAULT_DORMANT_TEARDOWN_DELAY_MS,
        }
    }
}

impl GpuConfig {
    #[must_use]
    pub fn is_default(&self) -> bool {
        let primary = self.primary.trim();
        (primary.is_empty() || primary.eq_ignore_ascii_case(DEFAULT_PRIMARY_GPU))
            && self.devices.is_empty()
            && self.secondary_copy_mode == SecondaryCopyMode::Auto
            && self.allow_dormant_secondary
            && self.dormant_teardown_delay_ms == DEFAULT_DORMANT_TEARDOWN_DELAY_MS
    }

    #[must_use]
    pub fn normalized(mut self) -> Self {
        let trimmed = self.primary.trim();
        self.primary = if trimmed.is_empty() {
            DEFAULT_PRIMARY_GPU.to_owned()
        } else {
            trimmed.to_owned()
        };
        self.devices = self
            .devices
            .into_iter()
            .map(|entry| entry.trim().to_owned())
            .filter(|entry| !entry.is_empty())
            .collect();
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_reports_is_default_and_handles_whitespace() {
        let cfg = GpuConfig::default();
        assert!(cfg.is_default());
        assert_eq!(cfg.primary, "auto");
        assert!(cfg.devices.is_empty());
        assert_eq!(cfg.secondary_copy_mode, SecondaryCopyMode::Auto);
        assert!(cfg.allow_dormant_secondary);
        assert_eq!(cfg.dormant_teardown_delay_ms, 5000);

        let spaced = GpuConfig {
            primary: "  AUTO  ".to_owned(),
            ..GpuConfig::default()
        };
        assert!(spaced.is_default());
        assert_eq!(spaced.normalized().primary, "AUTO");

        let custom = GpuConfig {
            primary: "0000:00:02.0".to_owned(),
            ..GpuConfig::default()
        };
        assert!(!custom.is_default());
    }

    #[test]
    fn partial_toml_fills_explicit_defaults_and_round_trips_kebab_case() {
        let decoded: GpuConfig = toml::from_str(
            r#"
primary = "dgpu"
secondary_copy_mode = "gpu-blit"
"#,
        )
        .expect("parse partial GpuConfig");
        assert_eq!(decoded.primary, "dgpu");
        assert!(decoded.devices.is_empty());
        assert_eq!(decoded.secondary_copy_mode, SecondaryCopyMode::GpuBlit);
        assert!(decoded.allow_dormant_secondary);
        assert_eq!(decoded.dormant_teardown_delay_ms, 5000);
        assert!(!decoded.is_default());

        let encoded = toml::to_string(&decoded).expect("serialize GpuConfig");
        assert!(encoded.contains(r#"secondary_copy_mode = "gpu-blit""#));
        let reloaded: GpuConfig = toml::from_str(&encoded).expect("re-parse GpuConfig");
        assert_eq!(reloaded, decoded);
    }

    #[test]
    fn secondary_copy_mode_parses_all_variants() {
        for (input, expected) in [
            ("auto", SecondaryCopyMode::Auto),
            ("zero-copy", SecondaryCopyMode::ZeroCopy),
            ("gpu-blit", SecondaryCopyMode::GpuBlit),
            ("cpu", SecondaryCopyMode::Cpu),
            (" GPU-BLIT ", SecondaryCopyMode::GpuBlit),
        ] {
            assert_eq!(input.parse::<SecondaryCopyMode>(), Ok(expected));
        }
        assert!("invalid".parse::<SecondaryCopyMode>().is_err());
    }
}
