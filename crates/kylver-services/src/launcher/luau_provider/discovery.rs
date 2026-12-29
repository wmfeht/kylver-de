// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kylver_luau::{ManifestSource, SearchProviderPlugin, discover_search_plugins_with_sources};

use super::LuauSearchProvider;
use crate::config::ShellConfig;
use crate::launcher::provider::{ProviderRegistry, SearchProvider};
use crate::launcher::search_providers::{FILES_PROVIDER_ID, FilesProvider};

pub const SEARCH_PROVIDERS_DIR_ENV_VAR: &str = "KYLVER_SEARCH_PROVIDERS_DIR";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SearchProviderPolicy {
    pub disabled_ids: BTreeSet<String>,
    pub settings_overrides: BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
}

#[must_use]
pub fn search_provider_policy(config: &ShellConfig) -> SearchProviderPolicy {
    let disabled_ids = config
        .extensions
        .disabled
        .iter()
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
        .collect();
    let mut settings_overrides = BTreeMap::new();
    for raw_id in config.extensions.settings.keys() {
        let id = raw_id.trim();
        if id.is_empty() {
            continue;
        }
        if let Some(obj) = config
            .extensions
            .extension_settings_json(id)
            .as_object()
            .cloned()
            && !obj.is_empty()
        {
            settings_overrides.insert(id.to_owned(), obj);
        }
    }
    SearchProviderPolicy {
        disabled_ids,
        settings_overrides,
    }
}

#[must_use]
pub fn discover_search_provider_dirs() -> Vec<(PathBuf, ManifestSource)> {
    let env_dir = std::env::var(SEARCH_PROVIDERS_DIR_ENV_VAR).ok();
    let user_dir = crate::config::kylver_config_dir().map(|cfg| cfg.join("search_providers"));
    discover_search_provider_dirs_with(
        env_dir.as_deref(),
        Path::new("/usr/share/kylver/search_providers"),
        user_dir,
    )
}

fn discover_search_provider_dirs_with(
    env_dir: Option<&str>,
    system_dir: &Path,
    user_dir: Option<PathBuf>,
) -> Vec<(PathBuf, ManifestSource)> {
    let mut dirs = Vec::new();
    if let Some(override_dir) = env_dir.map(str::trim).filter(|d| !d.is_empty()) {
        dirs.push((PathBuf::from(override_dir), ManifestSource::Bundled));
    } else if system_dir.is_dir() {
        dirs.push((system_dir.to_path_buf(), ManifestSource::Bundled));
    }
    if let Some(user) = user_dir {
        dirs.push((user, ManifestSource::User));
    }
    dirs
}

#[must_use]
pub fn build_provider_registry_from_dirs(
    dirs: &[(PathBuf, ManifestSource)],
    disabled_ids: BTreeSet<String>,
) -> ProviderRegistry {
    build_provider_registry_from_dirs_with_settings(dirs, disabled_ids, &BTreeMap::new())
}

#[must_use]
pub fn build_provider_registry_from_dirs_with_policy(
    dirs: &[(PathBuf, ManifestSource)],
    policy: &SearchProviderPolicy,
) -> ProviderRegistry {
    build_provider_registry_from_dirs_with_settings(
        dirs,
        policy.disabled_ids.clone(),
        &policy.settings_overrides,
    )
}

#[must_use]
pub fn build_provider_registry_from_dirs_with_settings(
    dirs: &[(PathBuf, ManifestSource)],
    disabled_ids: BTreeSet<String>,
    settings_overrides: &BTreeMap<String, serde_json::Map<String, serde_json::Value>>,
) -> ProviderRegistry {
    let (plugins, load_errors) = discover_search_plugins_with_sources(dirs);
    let mut bundled = Vec::new();
    let mut replacements = Vec::new();
    for plugin in plugins.into_values() {
        let is_bundled = plugin.source() == ManifestSource::Bundled;
        let id = plugin.manifest().id.clone();
        let mut luau_provider = LuauSearchProvider::new(plugin);
        if let Some(overrides) = settings_overrides.get(&id) {
            luau_provider = luau_provider.with_settings_overrides(overrides.clone());
        }
        let provider = Arc::new(luau_provider) as Arc<dyn SearchProvider>;
        if is_bundled {
            bundled.push(provider);
        } else {
            replacements.push(provider);
        }
    }
    if !bundled.iter().any(|p| p.id() == FILES_PROVIDER_ID) {
        bundled.push(Arc::new(FilesProvider::new()));
    }
    let defaults = ProviderRegistry::default_built_in().defaults().to_vec();
    let mut registry = ProviderRegistry::from_layers(defaults, bundled, replacements, disabled_ids);
    record_and_log_load_errors(&mut registry, &load_errors);
    registry
}

fn record_and_log_load_errors(
    registry: &mut ProviderRegistry,
    load_errors: &[(PathBuf, kylver_luau::LuauError)],
) {
    for (dir, err) in load_errors {
        let name = dir_basename(dir);
        let key = load_error_key(dir, err, name);
        let msg = sanitize_load_error_message(dir, name, err);
        tracing::warn!(provider = key, error = %err, "failed to load search provider plugin");
        registry.record_load_error(key, msg);
    }
}

fn dir_basename(dir: &Path) -> &str {
    dir.file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("unknown")
}

fn load_error_key<'a>(dir: &Path, err: &'a kylver_luau::LuauError, fallback: &'a str) -> &'a str {
    let dir_str = dir.to_string_lossy();
    let candidate = match err {
        kylver_luau::LuauError::InvalidManifest { id, .. } => Some(id.as_str()),
        kylver_luau::LuauError::Runtime { plugin_id, .. }
        | kylver_luau::LuauError::BudgetExceeded { plugin_id }
        | kylver_luau::LuauError::InvalidOutput { plugin_id, .. }
        | kylver_luau::LuauError::CapabilityDenied { plugin_id, .. } => Some(plugin_id.as_str()),
        _ => None,
    };
    candidate
        .map(str::trim)
        .filter(|id| !id.is_empty() && *id != dir_str.as_ref() && !id.contains(['/', '\\']))
        .unwrap_or(fallback)
}

fn sanitize_load_error_message(dir: &Path, name: &str, err: &kylver_luau::LuauError) -> String {
    let raw = match err {
        kylver_luau::LuauError::InvalidManifest { message, .. } => {
            format!("invalid manifest: {message}")
        }
        kylver_luau::LuauError::ManifestParse { source, .. } => {
            format!("invalid manifest.toml: {}", source.message())
        }
        kylver_luau::LuauError::Io { source, .. } => {
            format!("failed to read plugin file: {}", source.kind())
        }
        kylver_luau::LuauError::BudgetExceeded { .. } => {
            "plugin exceeded execution budget".to_owned()
        }
        kylver_luau::LuauError::InvalidOutput { message, .. } => {
            format!("invalid plugin output: {message}")
        }
        kylver_luau::LuauError::CapabilityDenied { capability, .. } => {
            format!("missing capability: {capability}")
        }
        _ => "failed to load search provider plugin".to_owned(),
    };
    let dir_str = dir.to_string_lossy();
    if dir_str.is_empty() {
        raw
    } else {
        raw.replace(dir_str.as_ref(), name)
    }
}

#[must_use]
pub fn load_single_luau_provider(dir: &Path, source: ManifestSource) -> Option<LuauSearchProvider> {
    match SearchProviderPlugin::load_from_dir(dir, source) {
        Ok(plugin) => Some(LuauSearchProvider::new(plugin)),
        Err(err) => {
            tracing::warn!(path = %dir.display(), error = %err, "failed to load search provider");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_dir_replaces_system_dir_and_keeps_user_dir_last() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let system = tmp.path().join("system");
        let override_dir = tmp.path().join("override");
        let user = tmp.path().join("user");
        std::fs::create_dir_all(&system).expect("mkdir system");
        std::fs::create_dir_all(&override_dir).expect("mkdir override");
        std::fs::create_dir_all(&user).expect("mkdir user");

        let with_env =
            discover_search_provider_dirs_with(override_dir.to_str(), &system, Some(user.clone()));
        assert_eq!(
            with_env,
            vec![
                (override_dir, ManifestSource::Bundled),
                (user.clone(), ManifestSource::User),
            ]
        );

        let without_env =
            discover_search_provider_dirs_with(Some("  "), &system, Some(user.clone()));
        assert_eq!(
            without_env,
            vec![
                (system, ManifestSource::Bundled),
                (user, ManifestSource::User),
            ]
        );
    }

    #[test]
    fn search_provider_policy_normalizes_disabled_ids_and_settings() {
        let mut cfg = ShellConfig::default();
        cfg.extensions.disabled = vec![
            "  kylver.windows  ".to_owned(),
            String::new(),
            "kylver.windows".to_owned(),
            "user.custom".to_owned(),
        ];
        cfg.extensions.set_extension_setting(
            "user.custom",
            "limit",
            serde_json::Value::Number(12.into()),
        );
        let policy = search_provider_policy(&cfg);
        assert_eq!(
            policy.disabled_ids,
            BTreeSet::from(["kylver.windows".to_owned(), "user.custom".to_owned()])
        );
        let settings = policy
            .settings_overrides
            .get("user.custom")
            .expect("custom settings");
        assert_eq!(settings.get("limit"), Some(&serde_json::json!(12)));
    }
}
