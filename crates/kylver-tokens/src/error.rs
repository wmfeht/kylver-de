// SPDX-License-Identifier: MIT

use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TokenError {
    #[error("invalid hex color `{0}` (expected #RGB, #RRGGBB, or #RRGGBBAA)")]
    InvalidHexColor(String),
    #[error("unknown theme preset `{0}`")]
    UnknownPreset(String),
    #[error("failed to parse theme TOML: {0}")]
    InvalidToml(String),
    #[error("invalid token value: {0}")]
    InvalidValue(String),
    #[error("failed to read theme file `{path}`: {message}")]
    Io { path: String, message: String },
}
