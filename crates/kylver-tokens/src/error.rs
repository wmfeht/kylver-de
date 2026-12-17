// SPDX-License-Identifier: MIT

//! Error types for color parsing and TOML theme loading.

use thiserror::Error;

/// Errors returned when parsing colors or loading TOML theme overrides.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TokenError {
    /// A hex color string was malformed or had an unsupported digit count.
    #[error("invalid hex color `{0}` (expected #RGB, #RRGGBB, or #RRGGBBAA)")]
    InvalidHexColor(String),
    /// A requested built-in theme preset name was not recognized.
    #[error("unknown theme preset `{0}`")]
    UnknownPreset(String),
    /// A TOML theme document could not be parsed.
    #[error("failed to parse theme TOML: {0}")]
    InvalidToml(String),
    /// A numeric or configuration value was invalid (for example non-finite).
    #[error("invalid token value: {0}")]
    InvalidValue(String),
    /// Reading a theme file from disk failed.
    #[error("failed to read theme file `{path}`: {message}")]
    Io {
        /// Path that failed to read.
        path: String,
        /// Underlying I/O error message.
        message: String,
    },
}
