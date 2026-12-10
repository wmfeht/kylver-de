//! Error types for the sandboxed Luau plugin runtime.

use std::path::PathBuf;

use thiserror::Error;

/// Errors returned while discovering, loading, validating, or executing Luau plugins.
#[derive(Debug, Error)]
pub enum LuauError {
    /// Reading a plugin manifest or `.luau` script from disk failed.
    #[error("i/o error at {path}: {source}")]
    Io {
        /// Path that failed.
        path: PathBuf,
        /// Underlying OS I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Parsing `manifest.toml` failed.
    #[error("invalid manifest at {path}: {source}")]
    ManifestParse {
        /// Path to the malformed `manifest.toml`.
        path: PathBuf,
        /// Underlying TOML parse error.
        #[source]
        source: toml::de::Error,
    },

    /// Manifest validation failed (e.g. missing entry or unsafe path traversal).
    #[error("invalid manifest `{id}`: {message}")]
    InvalidManifest {
        /// Plugin ID from the manifest (or directory name).
        id: String,
        /// Human-readable validation failure.
        message: String,
    },

    /// Luau VM compilation, sandboxing, or execution error.
    #[error("luau error in `{plugin_id}`: {source}")]
    Runtime {
        /// Plugin ID being executed.
        plugin_id: String,
        /// Underlying `mlua` error.
        #[source]
        source: mlua::Error,
    },

    /// Plugin exceeded its per-invocation CPU/time interrupt budget.
    #[error("luau plugin `{plugin_id}` exceeded execution budget")]
    BudgetExceeded {
        /// Plugin ID that timed out.
        plugin_id: String,
    },

    /// Plugin returned a table that violated the `WindowPose` or workflow action contract.
    #[error("invalid plugin output from `{plugin_id}`: {message}")]
    InvalidOutput {
        /// Plugin ID that produced invalid output.
        plugin_id: String,
        /// Explanation of the contract violation.
        message: String,
    },

    /// Plugin attempted to emit an action requiring an undeclared capability.
    #[error("plugin `{plugin_id}` lacks required capability `{capability}`")]
    CapabilityDenied {
        /// Plugin ID that violated its declared capabilities.
        plugin_id: String,
        /// Missing capability name.
        capability: &'static str,
    },

    /// Filesystem watcher setup failed.
    #[error("plugin watcher error: {0}")]
    Watcher(String),
}
