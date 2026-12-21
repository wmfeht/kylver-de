// SPDX-License-Identifier: MIT

use std::{
    fmt, fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use serde::{Deserialize, Serialize};

use super::{
    RuleSourceLayer, TransparencyRuleSection, WindowRuleConfig, WindowRuleMatch, classify_layer,
    parse_rule_file,
};

static NEXT_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RulePersistError {
    InvalidId(String),
    NotFound(String),
    Io { path: PathBuf, message: String },
    Toml { path: PathBuf, message: String },
}

impl fmt::Display for RulePersistError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidId(id) => write!(f, "invalid rule id '{id}'"),
            Self::NotFound(id) => write!(f, "rule '{id}' not found"),
            Self::Io { path, message } => write!(f, "{}: {message}", path.display()),
            Self::Toml { path, message } => write!(f, "{}: {message}", path.display()),
        }
    }
}

impl std::error::Error for RulePersistError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuleMutationKind {
    WroteUserFile,
    RemovedUserFile,
    SuppressedSystemRule,
    NoChange,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleMutationOutcome {
    pub id: String,
    pub path: PathBuf,
    pub kind: RuleMutationKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransparencyRuleUpsert {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matcher: Option<WindowRuleMatch>,
    pub transparency: TransparencyRuleSection,
}

pub fn sanitize_rule_id(raw: &str) -> Result<String, RulePersistError> {
    let trimmed = raw.trim();
    let trimmed = trimmed.strip_suffix(".toml").unwrap_or(trimmed);
    if trimmed.is_empty() || trimmed.starts_with('.') || trimmed.len() > 128 {
        return Err(RulePersistError::InvalidId(raw.to_owned()));
    }
    let valid_chars = trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !valid_chars {
        return Err(RulePersistError::InvalidId(raw.to_owned()));
    }
    Ok(trimmed.to_owned())
}

pub fn rule_file_path(user_dir: &Path, id: &str) -> Result<PathBuf, RulePersistError> {
    let clean = sanitize_rule_id(id)?;
    Ok(user_dir.join(format!("{clean}.toml")))
}

#[must_use]
pub const fn has_any_domain_section(config: &WindowRuleConfig) -> bool {
    config.placement.is_some() || config.transparency.is_some() || config.hdr.is_some()
}

fn find_system_rule_path(dirs: &[PathBuf], user_dir: &Path, filename: &str) -> Option<PathBuf> {
    let mut found = None;
    for dir in dirs {
        if classify_layer(dir, Some(user_dir)) != RuleSourceLayer::System {
            continue;
        }
        let candidate = dir.join(filename);
        if candidate.is_file() {
            found = Some(candidate);
        }
    }
    found
}

fn read_toml_table(path: &Path) -> Result<toml::Table, RulePersistError> {
    let content = fs::read_to_string(path).map_err(|err| RulePersistError::Io {
        path: path.to_path_buf(),
        message: err.to_string(),
    })?;
    toml::from_str::<toml::Table>(&content).map_err(|err| RulePersistError::Toml {
        path: path.to_path_buf(),
        message: err.to_string(),
    })
}

fn load_base_table(
    dirs: &[PathBuf],
    user_dir: &Path,
    filename: &str,
) -> Result<(toml::Table, Option<PathBuf>, bool), RulePersistError> {
    let user_path = user_dir.join(filename);
    let system_path = find_system_rule_path(dirs, user_dir, filename);
    let source = if user_path.is_file() {
        Some(user_path)
    } else {
        system_path.clone()
    };
    let table = match &source {
        Some(path) => read_toml_table(path)?,
        None => toml::Table::new(),
    };
    Ok((table, system_path, user_dir.join(filename).is_file()))
}

fn table_has_domain_section(table: &toml::Table) -> bool {
    ["placement", "transparency", "hdr"]
        .iter()
        .any(|key| table.contains_key(*key))
}

fn write_table_atomic(path: &Path, table: &toml::Table) -> Result<(), RulePersistError> {
    let serialized = toml::to_string_pretty(table).map_err(|err| RulePersistError::Toml {
        path: path.to_path_buf(),
        message: err.to_string(),
    })?;
    // Validate that the resulting file parses cleanly as a WindowRuleConfig before committing.
    let _: WindowRuleConfig =
        toml::from_str(&serialized).map_err(|err| RulePersistError::Toml {
            path: path.to_path_buf(),
            message: err.to_string(),
        })?;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|err| RulePersistError::Io {
        path: parent.to_path_buf(),
        message: err.to_string(),
    })?;
    let seq = NEXT_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        ".{}.tmp-{}-{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("rule"),
        std::process::id(),
        seq
    );
    let tmp_path = parent.join(tmp_name);
    let write_res = fs::write(&tmp_path, serialized).map_err(|err| RulePersistError::Io {
        path: tmp_path.clone(),
        message: err.to_string(),
    });
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    fs::rename(&tmp_path, path).map_err(|err| {
        let _ = fs::remove_file(&tmp_path);
        RulePersistError::Io {
            path: path.to_path_buf(),
            message: err.to_string(),
        }
    })
}

fn ensure_rule_table(table: &mut toml::Table) -> &mut toml::Table {
    if !matches!(table.get("rule"), Some(toml::Value::Table(_))) {
        table.insert("rule".to_owned(), toml::Value::Table(toml::Table::new()));
    }
    match table.get_mut("rule") {
        Some(toml::Value::Table(meta)) => meta,
        _ => unreachable!("rule table ensured above"),
    }
}

fn section_to_toml_value<T: Serialize>(
    path: &Path,
    value: &T,
) -> Result<toml::Value, RulePersistError> {
    toml::Value::try_from(value).map_err(|err| RulePersistError::Toml {
        path: path.to_path_buf(),
        message: err.to_string(),
    })
}

fn sanitize_transparency_section(section: &TransparencyRuleSection) -> TransparencyRuleSection {
    let opacity = section
        .opacity
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(0.0, 1.0));
    let unfocused_multiplier = section
        .unfocused_multiplier
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(0.0, 2.0));
    TransparencyRuleSection {
        mode: section.mode,
        opacity,
        unfocused_multiplier,
        blur: section.blur,
        fullscreen_exempt: section.fullscreen_exempt,
    }
}

pub fn upsert_transparency_rule(
    store_dirs: &[PathBuf],
    user_dir: &Path,
    spec: &TransparencyRuleUpsert,
) -> Result<RuleMutationOutcome, RulePersistError> {
    let id = sanitize_rule_id(&spec.id)?;
    let filename = format!("{id}.toml");
    let target_path = user_dir.join(&filename);
    let (mut table, _, _) = load_base_table(store_dirs, user_dir, &filename)?;

    let meta = ensure_rule_table(&mut table);
    meta.insert("id".to_owned(), toml::Value::String(id.clone()));
    if let Some(ref label) = spec.label {
        meta.insert("label".to_owned(), toml::Value::String(label.clone()));
    }
    if let Some(priority) = spec.priority {
        meta.insert(
            "priority".to_owned(),
            toml::Value::Integer(i64::from(priority)),
        );
    }
    let enabled = spec.enabled.unwrap_or(true);
    meta.insert("enabled".to_owned(), toml::Value::Boolean(enabled));

    if let Some(ref matcher) = spec.matcher {
        let val = section_to_toml_value(&target_path, matcher)?;
        table.insert("match".to_owned(), val);
    }

    let cleaned = sanitize_transparency_section(&spec.transparency);
    let transparency_val = section_to_toml_value(&target_path, &cleaned)?;
    table.insert("transparency".to_owned(), transparency_val);

    write_table_atomic(&target_path, &table)?;
    Ok(RuleMutationOutcome {
        id,
        path: target_path,
        kind: RuleMutationKind::WroteUserFile,
    })
}

pub fn clear_transparency_rule(
    store_dirs: &[PathBuf],
    user_dir: &Path,
    raw_id: &str,
) -> Result<RuleMutationOutcome, RulePersistError> {
    let id = sanitize_rule_id(raw_id)?;
    let filename = format!("{id}.toml");
    let target_path = user_dir.join(&filename);
    let (mut table, system_path, user_exists) = load_base_table(store_dirs, user_dir, &filename)?;

    if !user_exists && system_path.is_none() {
        return Ok(RuleMutationOutcome {
            id,
            path: target_path,
            kind: RuleMutationKind::NoChange,
        });
    }

    let system_has_transparency = system_path
        .as_deref()
        .and_then(|p| parse_rule_file(p, filename.clone(), RuleSourceLayer::System).ok())
        .is_some_and(|rule| rule.config.transparency.is_some());

    if !user_exists && !system_has_transparency {
        return Ok(RuleMutationOutcome {
            id,
            path: target_path,
            kind: RuleMutationKind::NoChange,
        });
    }

    table.remove("transparency");

    if table_has_domain_section(&table) {
        write_table_atomic(&target_path, &table)?;
        return Ok(RuleMutationOutcome {
            id,
            path: target_path,
            kind: RuleMutationKind::WroteUserFile,
        });
    }

    if system_has_transparency {
        let meta = ensure_rule_table(&mut table);
        meta.insert("id".to_owned(), toml::Value::String(id.clone()));
        meta.insert("enabled".to_owned(), toml::Value::Boolean(false));
        write_table_atomic(&target_path, &table)?;
        return Ok(RuleMutationOutcome {
            id,
            path: target_path,
            kind: RuleMutationKind::SuppressedSystemRule,
        });
    }

    if user_exists {
        fs::remove_file(&target_path).map_err(|err| RulePersistError::Io {
            path: target_path.clone(),
            message: err.to_string(),
        })?;
        return Ok(RuleMutationOutcome {
            id,
            path: target_path,
            kind: RuleMutationKind::RemovedUserFile,
        });
    }

    Ok(RuleMutationOutcome {
        id,
        path: target_path,
        kind: RuleMutationKind::NoChange,
    })
}

pub fn suppress_rule(
    store_dirs: &[PathBuf],
    user_dir: &Path,
    raw_id: &str,
) -> Result<RuleMutationOutcome, RulePersistError> {
    let id = sanitize_rule_id(raw_id)?;
    let filename = format!("{id}.toml");
    let target_path = user_dir.join(&filename);
    let (mut table, system_path, user_exists) = load_base_table(store_dirs, user_dir, &filename)?;

    if !user_exists && system_path.is_none() {
        return Err(RulePersistError::NotFound(id));
    }

    let meta = ensure_rule_table(&mut table);
    meta.insert("id".to_owned(), toml::Value::String(id.clone()));
    meta.insert("enabled".to_owned(), toml::Value::Boolean(false));
    write_table_atomic(&target_path, &table)?;

    let kind = if system_path.is_some() {
        RuleMutationKind::SuppressedSystemRule
    } else {
        RuleMutationKind::WroteUserFile
    };
    Ok(RuleMutationOutcome {
        id,
        path: target_path,
        kind,
    })
}
