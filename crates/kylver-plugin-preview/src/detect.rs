// SPDX-License-Identifier: MIT

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use kylver_luau::{ExtensionKind, ExtensionManifest, PluginKind as LuauPluginKind, PluginManifest};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectedKind {
    ShellExtension,
    ChromeDecoration,
    DesktopWidget,
}

impl DetectedKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ShellExtension => "extension",
            Self::ChromeDecoration => "decoration",
            Self::DesktopWidget => "desktop",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedPlugin {
    pub kind: DetectedKind,
    pub id: String,
    pub name: String,
    pub version: String,
    pub dir: PathBuf,
    pub manifest_path: PathBuf,
    pub entry_path: PathBuf,
}

pub fn detect_plugin(path: &Path) -> Result<DetectedPlugin> {
    if !path.exists() {
        bail!("plugin path does not exist: {}", path.display());
    }
    if !path.is_dir() {
        bail!("plugin path must be a directory: {}", path.display());
    }
    let dir = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let manifest_path = dir.join("manifest.toml");
    if !manifest_path.is_file() {
        bail!("missing manifest.toml in {}", dir.display());
    }

    let raw = std::fs::read_to_string(&manifest_path)
        .with_context(|| format!("failed to read {}", manifest_path.display()))?;
    let table: toml::Value = toml::from_str(&raw)
        .with_context(|| format!("invalid TOML in {}", manifest_path.display()))?;

    if let Some(kind_value) = table.get("kind").and_then(toml::Value::as_str) {
        let manifest = PluginManifest::from_file(&manifest_path).with_context(|| {
            format!(
                "invalid plugin manifest {} (kind = {kind_value:?})",
                manifest_path.display()
            )
        })?;
        return match manifest.kind {
            LuauPluginKind::Decoration => Ok(DetectedPlugin {
                kind: DetectedKind::ChromeDecoration,
                entry_path: manifest.entry_path(&dir),
                id: manifest.id,
                name: manifest.name,
                version: manifest.version,
                dir,
                manifest_path,
            }),
            other => bail!(
                "unsupported plugin kind `{other:?}` in {}; kylver-plugin-preview supports shell extensions (`kinds = [...]`) and chrome decoration packs (`kind = \"decoration\"`)",
                manifest_path.display()
            ),
        };
    }

    if table.get("kind").is_some() {
        bail!(
            "`kind` in {} must be a string (expected \"decoration\")",
            manifest_path.display()
        );
    }

    let manifest = ExtensionManifest::from_toml_str(&raw, &manifest_path).with_context(|| {
        format!(
            "invalid shell extension manifest {}",
            manifest_path.display()
        )
    })?;
    let kind = if manifest.has_kind(ExtensionKind::Desktop) {
        DetectedKind::DesktopWidget
    } else {
        DetectedKind::ShellExtension
    };
    Ok(DetectedPlugin {
        kind,
        entry_path: dir.join(&manifest.entry),
        id: manifest.id,
        name: manifest.name,
        version: manifest.version,
        dir,
        manifest_path,
    })
}
