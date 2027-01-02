// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum LuauError {
    #[error("i/o error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("invalid manifest at {path}: {source}")]
    ManifestParse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },

    #[error("invalid manifest `{id}`: {message}")]
    InvalidManifest { id: String, message: String },

    #[error("invalid manifest for extension '{extension_id}': {message}")]
    ManifestValidation {
        extension_id: String,
        message: String,
    },

    #[error(
        "unsupported desktop widget API version {version} for extension '{extension_id}' (supported: 1)"
    )]
    UnsupportedDesktopApiVersion { extension_id: String, version: u32 },

    #[error("luau error in `{plugin_id}`: {source}")]
    Runtime {
        plugin_id: String,
        #[source]
        source: mlua::Error,
    },

    #[error("Luau runtime error in extension '{extension_id}': {message}")]
    ExtensionRuntime {
        extension_id: String,
        message: String,
        traceback: String,
    },

    #[error("luau plugin `{plugin_id}` exceeded execution budget")]
    BudgetExceeded { plugin_id: String },

    #[error("extension '{extension_id}' exceeded interrupt budget ({budget_ms}ms)")]
    InterruptTimeout {
        extension_id: String,
        budget_ms: u64,
    },

    #[error("invalid plugin output from `{plugin_id}`: {message}")]
    InvalidOutput { plugin_id: String, message: String },

    #[error("invalid ViewNode at {path}: {message}")]
    ViewNodeLowering { path: String, message: String },

    #[error("plugin `{plugin_id}` lacks required capability `{capability}`")]
    CapabilityDenied {
        plugin_id: String,
        capability: &'static str,
    },

    #[error("extension '{extension_id}' is missing required capability '{capability}' for {api}")]
    ExtensionCapabilityDenied {
        extension_id: String,
        capability: String,
        api: String,
    },

    #[error("extension '{0}' not found")]
    ExtensionNotFound(String),

    #[error("IPC target '{0}' is not registered")]
    IpcTargetNotFound(String),

    #[error("host error: {0}")]
    Host(#[from] HostError),

    #[error("invalid keybinds file at {path}: {source}")]
    KeybindsParse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },

    #[error("failed to serialize keybinds.toml: {0}")]
    KeybindsSerialize(#[from] toml::ser::Error),

    #[error("invalid layouts config at {path}: {source}")]
    LayoutConfigParse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },

    #[error("invalid key chord `{chord}`: {message}")]
    InvalidKeyChord { chord: String, message: String },

    #[error("plugin watcher error: {0}")]
    Watcher(String),
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum HostError {
    #[error("unsupported host operation: {0}")]
    Unsupported(String),

    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("{0}")]
    OperationFailed(String),
}

pub type HostResult<T> = Result<T, HostError>;
