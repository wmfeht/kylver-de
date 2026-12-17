// SPDX-License-Identifier: MIT

//! Error types for the sandboxed Luau plugin and shell extension runtimes.

use std::path::PathBuf;

use thiserror::Error;

/// Errors returned while discovering, loading, validating, or executing Luau plugins and shell
/// extensions.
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

    /// Shell extension manifest failed semantic validation (e.g. invalid ID, duplicate setting key,
    /// unsafe entry path, or colliding modal commands).
    #[error("invalid manifest for extension '{extension_id}': {message}")]
    ManifestValidation {
        /// Extension ID from the manifest.
        extension_id: String,
        /// Human-readable validation failure.
        message: String,
    },

    /// Luau VM compilation, sandboxing, or execution error for compositor layout/workflow plugins.
    #[error("luau error in `{plugin_id}`: {source}")]
    Runtime {
        /// Plugin ID being executed.
        plugin_id: String,
        /// Underlying `mlua` error.
        #[source]
        source: mlua::Error,
    },

    /// Runtime error with structured message and traceback inside a shell extension callback.
    #[error("Luau runtime error in extension '{extension_id}': {message}")]
    ExtensionRuntime {
        /// Extension ID being executed.
        extension_id: String,
        /// Error message produced by Luau or a host callback.
        message: String,
        /// Luau stack traceback, when available.
        traceback: String,
    },

    /// Plugin exceeded its per-invocation CPU/time interrupt budget.
    #[error("luau plugin `{plugin_id}` exceeded execution budget")]
    BudgetExceeded {
        /// Plugin ID that timed out.
        plugin_id: String,
    },

    /// Shell extension exceeded its configured per-turn CPU interrupt budget.
    #[error("extension '{extension_id}' exceeded interrupt budget ({budget_ms}ms)")]
    InterruptTimeout {
        /// Extension ID that timed out.
        extension_id: String,
        /// Configured budget in milliseconds.
        budget_ms: u64,
    },

    /// Plugin returned a table that violated the `WindowPose` or workflow action contract.
    #[error("invalid plugin output from `{plugin_id}`: {message}")]
    InvalidOutput {
        /// Plugin ID that produced invalid output.
        plugin_id: String,
        /// Explanation of the contract violation.
        message: String,
    },

    /// Failed to lower a Luau table/value into a declarative [`crate::ViewNode`].
    #[error("invalid ViewNode at {path}: {message}")]
    ViewNodeLowering {
        /// Structural path inside the returned node tree where lowering failed.
        path: String,
        /// Explanation of the schema violation.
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

    /// Extension attempted to invoke a host API without declaring the required capability.
    #[error("extension '{extension_id}' is missing required capability '{capability}' for {api}")]
    ExtensionCapabilityDenied {
        /// Extension ID that violated its declared capabilities.
        extension_id: String,
        /// Missing capability name.
        capability: String,
        /// Host API path that was invoked.
        api: String,
    },

    /// Extension ID was not found in [`crate::ExtensionManager`].
    #[error("extension '{0}' not found")]
    ExtensionNotFound(String),

    /// IPC target was not registered by any loaded extension.
    #[error("IPC target '{0}' is not registered")]
    IpcTargetNotFound(String),

    /// Host bridge returned an error.
    #[error("host error: {0}")]
    Host(#[from] HostError),

    /// Parsing `keybinds.toml` failed.
    #[error("invalid keybinds file at {path}: {source}")]
    KeybindsParse {
        /// Path to the malformed `keybinds.toml`.
        path: PathBuf,
        /// Underlying TOML parse error.
        #[source]
        source: toml::de::Error,
    },

    /// Serializing `keybinds.toml` failed.
    #[error("failed to serialize keybinds.toml: {0}")]
    KeybindsSerialize(#[from] toml::ser::Error),

    /// Parsing `layouts.toml` failed.
    #[error("invalid layouts config at {path}: {source}")]
    LayoutConfigParse {
        /// Path to the malformed `layouts.toml`.
        path: PathBuf,
        /// Underlying TOML parse error.
        #[source]
        source: toml::de::Error,
    },

    /// A declarative keybind override contained an invalid chord syntax.
    #[error("invalid key chord `{chord}`: {message}")]
    InvalidKeyChord {
        /// Raw chord string that failed validation.
        chord: String,
        /// Human-readable parse failure reason.
        message: String,
    },

    /// Filesystem watcher setup failed.
    #[error("plugin watcher error: {0}")]
    Watcher(String),
}

/// Errors returned by [`crate::HostBridge`] implementations.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum HostError {
    /// Capability or operation is not implemented by the active host bridge.
    #[error("unsupported host operation: {0}")]
    Unsupported(String),

    /// Invalid argument passed from Luau into the host bridge.
    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    /// Resource, socket handle, or file not found.
    #[error("not found: {0}")]
    NotFound(String),

    /// Operation failed in the underlying host service.
    #[error("{0}")]
    OperationFailed(String),
}

/// Convenience result alias for [`crate::HostBridge`] methods.
pub type HostResult<T> = Result<T, HostError>;
