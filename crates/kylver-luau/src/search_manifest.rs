// SPDX-License-Identifier: MIT

use std::collections::HashSet;
use std::fmt;
use std::path::{Component, Path};

use serde::{Deserialize, Serialize};

use crate::error::LuauError;
use crate::ext_manifest::{SettingFieldSchema, validate_settings_schema};

pub const DEFAULT_SEARCH_PROVIDER_PRIORITY: u16 = 200;
pub const MAX_PREDICATES_PER_PROVIDER: usize = 16;
pub const MAX_PREDICATE_ALIASES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SearchCapability {
    Apps,
    Menu,
    Windows,
    RecentFiles,
    Files,
    Calculator,
    CommandRunner,
}

impl SearchCapability {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Apps => "apps",
            Self::Menu => "menu",
            Self::Windows => "windows",
            Self::RecentFiles => "recent-files",
            Self::Files => "files",
            Self::Calculator => "calculator",
            Self::CommandRunner => "command-runner",
        }
    }
}

impl fmt::Display for SearchCapability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PredicateKind {
    Prefix,
    Named,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct NormalizedPredicate {
    pub kind: PredicateKind,
    pub value: String,
    pub canonical: String,
}

impl NormalizedPredicate {
    pub fn prefix(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("predicate prefix must not be empty".to_owned());
        }
        if trimmed.chars().any(char::is_control) {
            return Err("predicate prefix must not contain control characters".to_owned());
        }
        if trimmed.chars().any(char::is_whitespace) {
            return Err("predicate prefix must not contain whitespace".to_owned());
        }
        let value = trimmed.to_owned();
        let canonical = format!("prefix:{value}");
        Ok(Self {
            kind: PredicateKind::Prefix,
            value,
            canonical,
        })
    }

    pub fn named(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim().to_ascii_lowercase();
        if trimmed.is_empty() {
            return Err("named predicate must not be empty".to_owned());
        }
        if !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':'))
        {
            return Err(format!(
                "named predicate '{trimmed}' may only contain ASCII letters, digits, '.', '-', '_', and ':'"
            ));
        }
        let canonical = format!("named:{trimmed}");
        Ok(Self {
            kind: PredicateKind::Named,
            value: trimmed,
            canonical,
        })
    }

    pub fn parse_spec(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if let Some(rest) = trimmed.strip_prefix("prefix:") {
            return Self::prefix(rest);
        }
        if let Some(rest) = trimmed.strip_prefix("named:") {
            return Self::named(rest);
        }
        Self::prefix(trimmed)
    }

    #[must_use]
    pub fn display_trigger(&self) -> &str {
        &self.value
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PredicateSpec {
    Shorthand(String),
    Table {
        #[serde(default)]
        prefix: Option<String>,
        #[serde(default)]
        named: Option<String>,
        #[serde(default)]
        aliases: Vec<String>,
    },
}

impl PredicateSpec {
    pub fn normalize(&self) -> Result<Vec<NormalizedPredicate>, String> {
        match self {
            Self::Shorthand(raw) => Ok(vec![NormalizedPredicate::parse_spec(raw)?]),
            Self::Table {
                prefix,
                named,
                aliases,
            } => normalize_table_predicate(prefix.as_deref(), named.as_deref(), aliases),
        }
    }
}

fn normalize_table_predicate(
    prefix: Option<&str>,
    named: Option<&str>,
    aliases: &[String],
) -> Result<Vec<NormalizedPredicate>, String> {
    let primary = match (prefix, named) {
        (Some(p), None) => NormalizedPredicate::prefix(p)?,
        (None, Some(n)) => NormalizedPredicate::named(n)?,
        _ => {
            return Err(
                "predicate table must declare exactly one of 'prefix' or 'named'".to_owned(),
            );
        }
    };
    if aliases.len() > MAX_PREDICATE_ALIASES {
        return Err(format!(
            "predicate '{}' declares {} aliases, exceeding maximum of {MAX_PREDICATE_ALIASES}",
            primary.canonical,
            aliases.len()
        ));
    }
    let kind = primary.kind;
    let mut out = vec![primary];
    for alias in aliases {
        let parsed = match kind {
            PredicateKind::Prefix => {
                let raw = alias.trim();
                NormalizedPredicate::prefix(raw.strip_prefix("prefix:").unwrap_or(raw))?
            }
            PredicateKind::Named => {
                let raw = alias.trim();
                NormalizedPredicate::named(raw.strip_prefix("named:").unwrap_or(raw))?
            }
        };
        out.push(parsed);
    }
    Ok(out)
}

fn default_entry() -> String {
    "init.luau".to_owned()
}

fn default_version() -> String {
    "1.0.0".to_owned()
}

fn default_priority() -> u16 {
    DEFAULT_SEARCH_PROVIDER_PRIORITY
}

fn default_true() -> bool {
    true
}

fn default_scopes() -> Vec<String> {
    vec!["root".to_owned()]
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchProviderManifest {
    pub id: String,
    pub name: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_entry")]
    pub entry: String,
    #[serde(default = "default_priority")]
    pub priority: u16,
    #[serde(default)]
    pub general_search: bool,
    #[serde(default = "default_scopes")]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub predicates: Vec<PredicateSpec>,
    #[serde(default)]
    pub capabilities: Vec<SearchCapability>,
    #[serde(default = "default_true")]
    pub enabled_by_default: bool,
    #[serde(default)]
    pub replaces: Vec<String>,
    #[serde(default)]
    pub defaults: serde_json::Map<String, serde_json::Value>,
    #[serde(default)]
    pub settings_schema: Vec<SettingFieldSchema>,
}

impl SearchProviderManifest {
    pub fn from_toml_str(source: &str, path: &Path) -> Result<Self, LuauError> {
        let manifest: Self = toml::from_str(source).map_err(|source| LuauError::ManifestParse {
            path: path.to_path_buf(),
            source,
        })?;
        manifest.validate()?;
        Ok(manifest)
    }

    #[must_use]
    pub fn has_capability(&self, capability: SearchCapability) -> bool {
        self.capabilities.contains(&capability)
    }

    #[must_use]
    pub fn supports_scope(&self, scope: &str) -> bool {
        self.scopes
            .iter()
            .any(|s| s == "*" || s.eq_ignore_ascii_case(scope))
    }

    pub fn normalized_predicates(&self) -> Result<Vec<NormalizedPredicate>, LuauError> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for spec in &self.predicates {
            let items = spec
                .normalize()
                .map_err(|message| LuauError::InvalidManifest {
                    id: self.id.clone(),
                    message,
                })?;
            for item in items {
                if seen.insert(item.canonical.clone()) {
                    out.push(item);
                }
            }
        }
        Ok(out)
    }
}

impl SearchProviderManifest {
    pub fn validate(&self) -> Result<(), LuauError> {
        let checker = ManifestChecker { manifest: self };
        checker.validate_id()?;
        checker.validate_non_empty("name", &self.name)?;
        checker.validate_non_empty("version", &self.version)?;
        checker.validate_entry_path()?;
        checker.validate_scopes()?;
        checker.validate_predicates()?;
        validate_settings_schema(&self.id, &self.settings_schema)?;
        Ok(())
    }
}

struct ManifestChecker<'a> {
    manifest: &'a SearchProviderManifest,
}

impl ManifestChecker<'_> {
    fn err(&self, message: impl Into<String>) -> LuauError {
        LuauError::InvalidManifest {
            id: self.manifest.id.clone(),
            message: message.into(),
        }
    }

    fn validate_id(&self) -> Result<(), LuauError> {
        let id = &self.manifest.id;
        let trimmed = id.trim();
        if trimmed.is_empty() || trimmed != id {
            return Err(self.err("manifest 'id' must be non-empty without surrounding whitespace"));
        }
        if !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        {
            return Err(
                self.err("manifest 'id' may only contain ASCII letters, digits, '.', '-', and '_'")
            );
        }
        Ok(())
    }

    fn validate_non_empty(&self, field: &str, value: &str) -> Result<(), LuauError> {
        if value.trim().is_empty() {
            return Err(self.err(format!("manifest '{field}' must not be empty")));
        }
        Ok(())
    }

    fn validate_entry_path(&self) -> Result<(), LuauError> {
        let entry = &self.manifest.entry;
        self.validate_non_empty("entry", entry)?;
        let path = Path::new(entry);
        if path.is_absolute() {
            return Err(self.err(format!("manifest 'entry' must be relative, got '{entry}'")));
        }
        for component in path.components() {
            if matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            ) {
                return Err(self.err(format!(
                    "manifest 'entry' must not escape plugin dir: '{entry}'"
                )));
            }
        }
        Ok(())
    }

    fn validate_scopes(&self) -> Result<(), LuauError> {
        for scope in &self.manifest.scopes {
            if !is_valid_scope(scope) {
                return Err(self.err(format!("invalid scope '{scope}'")));
            }
        }
        Ok(())
    }

    fn validate_predicates(&self) -> Result<(), LuauError> {
        let specs = &self.manifest.predicates;
        if specs.len() > MAX_PREDICATES_PER_PROVIDER {
            return Err(self.err(format!(
                "manifest declares {} predicates, exceeding maximum of {MAX_PREDICATES_PER_PROVIDER}",
                specs.len()
            )));
        }
        let mut seen = HashSet::new();
        for spec in specs {
            let normalized = spec.normalize().map_err(|message| self.err(message))?;
            for pred in normalized {
                if !seen.insert(pred.canonical.clone()) {
                    return Err(self.err(format!("duplicate predicate claim '{}'", pred.canonical)));
                }
            }
        }
        Ok(())
    }
}

fn is_valid_scope(scope: &str) -> bool {
    let trimmed = scope.trim();
    if trimmed.is_empty() || trimmed != scope {
        return false;
    }
    !trimmed.chars().any(char::is_control)
}
