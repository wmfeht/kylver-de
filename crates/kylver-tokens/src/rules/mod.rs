// SPDX-License-Identifier: MIT

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    hdr::{HdrContentPatch, MatchPattern, SdrToHdrPatch},
    paths::{default_rules_dirs, user_rules_dir},
};

mod persist;
#[cfg(test)]
mod tests;

pub use persist::{
    RuleMutationKind, RuleMutationOutcome, RulePersistError, TransparencyRuleUpsert,
    clear_transparency_rule, has_any_domain_section, rule_file_path, sanitize_rule_id,
    suppress_rule, upsert_transparency_rule,
};

const fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleMeta {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub priority: i32,
}

impl Default for RuleMeta {
    fn default() -> Self {
        Self {
            id: String::new(),
            label: String::new(),
            enabled: true,
            priority: 0,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowRuleMatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<MatchPattern>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<MatchPattern>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<MatchPattern>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_serial: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialog: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modal: Option<bool>,
}

impl WindowRuleMatch {
    #[must_use]
    pub const fn specificity_tier(&self) -> u8 {
        match (&self.app_id, &self.title) {
            (Some(MatchPattern::Exact(_)), Some(MatchPattern::Exact(_))) => 6,
            (Some(MatchPattern::Exact(_)), Some(MatchPattern::Glob(_))) => 5,
            (Some(MatchPattern::Exact(_)), None) => 4,
            (Some(MatchPattern::Glob(_)), Some(MatchPattern::Exact(_))) => 3,
            (Some(MatchPattern::Glob(_)), Some(MatchPattern::Glob(_))) => 2,
            (Some(MatchPattern::Glob(_)), None) => 1,
            (None, _) => 0,
        }
    }

    #[must_use]
    pub const fn tag_specificity_tier(&self) -> u8 {
        match &self.tag {
            Some(MatchPattern::Exact(_)) => 2,
            Some(MatchPattern::Glob(_)) => 1,
            None => 0,
        }
    }

    #[must_use]
    pub fn is_output_scoped(&self) -> bool {
        has_non_empty(self.output.as_deref())
            || has_non_empty(self.output_serial.as_deref())
            || has_non_empty(self.output_name.as_deref())
    }

    #[must_use]
    pub const fn has_criterion(&self) -> bool {
        self.app_id.is_some()
            || self.title.is_some()
            || self.tag.is_some()
            || self.dialog.is_some()
            || self.modal.is_some()
    }
}

fn has_non_empty(value: Option<&str>) -> bool {
    value.is_some_and(|s| !s.trim().is_empty())
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlacementRuleSection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub floating: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub centered: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_size: Option<[u32; 2]>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TransparencyMode {
    #[default]
    Compositor,
    Native,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransparencyRuleSection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<TransparencyMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opacity: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unfocused_multiplier: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blur: Option<bool>,
    #[serde(default = "default_true")]
    pub fullscreen_exempt: bool,
}

impl Default for TransparencyRuleSection {
    fn default() -> Self {
        Self {
            mode: None,
            opacity: None,
            unfocused_multiplier: None,
            blur: None,
            fullscreen_exempt: true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HdrRuleSection {
    #[serde(default)]
    pub sdr: SdrToHdrPatch,
    #[serde(default)]
    pub hdr: HdrContentPatch,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WindowRuleConfig {
    #[serde(default)]
    pub rule: RuleMeta,
    #[serde(default, rename = "match")]
    pub matcher: WindowRuleMatch,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<PlacementRuleSection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transparency: Option<TransparencyRuleSection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdr: Option<HdrRuleSection>,
}

// Variant order is ranking order: later variants outrank earlier ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuleSourceLayer {
    System,
    User,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowRule {
    pub filename: String,
    pub path: PathBuf,
    pub layer: RuleSourceLayer,
    pub config: WindowRuleConfig,
}

impl WindowRule {
    #[must_use]
    pub fn id(&self) -> &str {
        self.config.rule.id.as_str()
    }

    #[must_use]
    pub const fn enabled(&self) -> bool {
        self.config.rule.enabled
    }

    #[must_use]
    pub const fn priority(&self) -> i32 {
        self.config.rule.priority
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleLoadError {
    pub path: PathBuf,
    pub message: String,
}

fn is_visible_rule_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| !name.starts_with('.'))
        && path.extension().and_then(|ext| ext.to_str()) == Some("toml")
}

fn filename_stem(filename: &str) -> &str {
    filename.strip_suffix(".toml").unwrap_or(filename)
}

fn parse_rule_file(
    path: &Path,
    filename: String,
    layer: RuleSourceLayer,
) -> Result<WindowRule, RuleLoadError> {
    let content = fs::read_to_string(path).map_err(|err| RuleLoadError {
        path: path.to_path_buf(),
        message: err.to_string(),
    })?;
    let mut config: WindowRuleConfig = toml::from_str(&content).map_err(|err| RuleLoadError {
        path: path.to_path_buf(),
        message: err.to_string(),
    })?;
    if config.rule.id.trim().is_empty() {
        config.rule.id = filename_stem(&filename).to_owned();
    }
    Ok(WindowRule {
        filename,
        path: path.to_path_buf(),
        layer,
        config,
    })
}

fn classify_layer(dir: &Path, user_dir: Option<&Path>) -> RuleSourceLayer {
    let normalized_dir = crate::paths::normalize_lexical(dir);
    if user_dir.is_some_and(|u| crate::paths::normalize_lexical(u) == normalized_dir) {
        RuleSourceLayer::User
    } else {
        RuleSourceLayer::System
    }
}

fn collect_sorted_rule_entries(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<(String, PathBuf)> = read_dir
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !is_visible_rule_file(&path) || !path.is_file() {
                return None;
            }
            let filename = path.file_name()?.to_str()?.to_owned();
            Some((filename, path))
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries
}

#[must_use]
pub fn discover_rules_in_dirs(
    dirs: &[PathBuf],
    user_dir: Option<&Path>,
) -> (Vec<WindowRule>, Vec<RuleLoadError>) {
    let mut merged: BTreeMap<String, WindowRule> = BTreeMap::new();
    let mut errors = Vec::new();

    for dir in dirs {
        let layer = classify_layer(dir, user_dir);
        for (filename, path) in collect_sorted_rule_entries(dir) {
            match parse_rule_file(&path, filename.clone(), layer) {
                Ok(rule) => {
                    merged.insert(filename, rule);
                }
                Err(err) => errors.push(err),
            }
        }
    }

    (merged.into_values().collect(), errors)
}

#[derive(Debug, Clone)]
pub struct WindowRuleStore {
    dirs: Vec<PathBuf>,
    user_dir: Option<PathBuf>,
    rules: Vec<WindowRule>,
    last_errors: Vec<RuleLoadError>,
}

impl WindowRuleStore {
    #[must_use]
    pub fn in_memory(rules: Vec<WindowRule>) -> Self {
        Self {
            dirs: Vec::new(),
            user_dir: None,
            rules,
            last_errors: Vec::new(),
        }
    }

    #[must_use]
    pub fn load_default() -> Self {
        let dirs = default_rules_dirs();
        let user_dir = user_rules_dir();
        Self::load_from_dirs(dirs, user_dir)
    }

    #[must_use]
    pub fn load_from_dirs(dirs: Vec<PathBuf>, user_dir: Option<PathBuf>) -> Self {
        let (rules, last_errors) = discover_rules_in_dirs(&dirs, user_dir.as_deref());
        Self {
            dirs,
            user_dir,
            rules,
            last_errors,
        }
    }

    pub fn reload(&mut self) -> &[RuleLoadError] {
        if self.dirs.is_empty() {
            return &[];
        }
        let (rules, errors) = discover_rules_in_dirs(&self.dirs, self.user_dir.as_deref());
        self.rules = rules;
        self.last_errors = errors;
        &self.last_errors
    }

    #[must_use]
    pub fn rules(&self) -> &[WindowRule] {
        &self.rules
    }

    #[must_use]
    pub fn dirs(&self) -> &[PathBuf] {
        &self.dirs
    }

    #[must_use]
    pub fn user_dir(&self) -> Option<&Path> {
        self.user_dir.as_deref()
    }

    #[must_use]
    pub fn last_errors(&self) -> &[RuleLoadError] {
        &self.last_errors
    }
}
