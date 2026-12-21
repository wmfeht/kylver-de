// SPDX-License-Identifier: MIT

use std::{
    fmt, fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use serde::{Deserialize, Serialize};

use super::{
    RuleSourceLayer, TransparencyRuleSection, WindowRuleConfig, WindowRuleMatch, classify_layer,
    discover_rules_in_dirs, parse_rule_file,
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

fn resolve_rule_filename(store_dirs: &[PathBuf], user_dir: &Path, id: &str) -> String {
    let user_norm = crate::paths::normalize_lexical(user_dir);
    let owned_dirs;
    let search_dirs: &[PathBuf] = if store_dirs
        .iter()
        .any(|d| crate::paths::normalize_lexical(d) == user_norm)
    {
        store_dirs
    } else {
        owned_dirs = store_dirs
            .iter()
            .cloned()
            .chain(std::iter::once(user_dir.to_path_buf()))
            .collect::<Vec<_>>();
        &owned_dirs
    };
    let (rules, _) = discover_rules_in_dirs(search_dirs, Some(user_dir));
    let mut matched = None;
    for rule in rules {
        if rule.id() != id {
            continue;
        }
        if rule.layer == RuleSourceLayer::User {
            return rule.filename;
        }
        matched = Some(rule.filename);
    }
    matched.unwrap_or_else(|| format!("{id}.toml"))
}

pub fn upsert_transparency_rule(
    store_dirs: &[PathBuf],
    user_dir: &Path,
    spec: &TransparencyRuleUpsert,
) -> Result<RuleMutationOutcome, RulePersistError> {
    let id = sanitize_rule_id(&spec.id)?;
    let filename = resolve_rule_filename(store_dirs, user_dir, &id);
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
    if let Some(enabled) = spec.enabled {
        meta.insert("enabled".to_owned(), toml::Value::Boolean(enabled));
    } else if !meta.contains_key("enabled") {
        meta.insert("enabled".to_owned(), toml::Value::Boolean(true));
    }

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
    let filename = resolve_rule_filename(store_dirs, user_dir, &id);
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

    if (!user_exists && !system_has_transparency)
        || (user_exists && !table.contains_key("transparency"))
    {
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
    let filename = resolve_rule_filename(store_dirs, user_dir, &id);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::TransparencyMode;

    #[test]
    fn upsert_preserves_disabled_flag_when_enabled_is_none() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let user_dir = tmp.path().join("user");
        fs::create_dir_all(&user_dir).expect("mkdir");
        let file = user_dir.join("disabled.toml");
        fs::write(
            &file,
            r#"
[rule]
id = "disabled"
enabled = false

[match]
app_id = { mode = "exact", value = "foot" }

[transparency]
mode = "compositor"
opacity = 0.8
"#,
        )
        .expect("write");

        let spec = TransparencyRuleUpsert {
            id: "disabled".to_owned(),
            label: None,
            priority: None,
            enabled: None,
            matcher: None,
            transparency: TransparencyRuleSection {
                mode: Some(TransparencyMode::Compositor),
                opacity: Some(0.6),
                unfocused_multiplier: None,
                blur: Some(true),
                fullscreen_exempt: true,
            },
        };
        let outcome = upsert_transparency_rule(std::slice::from_ref(&user_dir), &user_dir, &spec)
            .expect("upsert");
        assert_eq!(outcome.path, file);
        let parsed = parse_rule_file(&file, "disabled.toml".to_owned(), RuleSourceLayer::User)
            .expect("parse");
        assert!(!parsed.config.rule.enabled);
        assert_eq!(
            parsed.config.transparency.and_then(|t| t.opacity),
            Some(0.6)
        );
    }

    #[test]
    fn resolves_filename_from_rule_id_for_upsert_clear_and_suppress() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let sys_dir = tmp.path().join("sys");
        let user_dir = tmp.path().join("user");
        fs::create_dir_all(&sys_dir).expect("mkdir sys");
        fs::create_dir_all(&user_dir).expect("mkdir user");
        fs::write(
            sys_dir.join("00-foot.toml"),
            r#"
[rule]
id = "foot-glass"
label = "Foot"
enabled = true

[match]
app_id = { mode = "exact", value = "foot" }

[placement]
floating = true

[transparency]
mode = "native"
blur = true
"#,
        )
        .expect("write sys");
        let dirs = vec![sys_dir, user_dir.clone()];

        let upsert = upsert_transparency_rule(
            &dirs,
            &user_dir,
            &TransparencyRuleUpsert {
                id: "foot-glass".to_owned(),
                label: None,
                priority: None,
                enabled: None,
                matcher: None,
                transparency: TransparencyRuleSection {
                    mode: Some(TransparencyMode::Compositor),
                    opacity: Some(0.7),
                    unfocused_multiplier: None,
                    blur: Some(true),
                    fullscreen_exempt: false,
                },
            },
        )
        .expect("upsert");
        assert_eq!(upsert.path, user_dir.join("00-foot.toml"));
        assert!(!user_dir.join("foot-glass.toml").exists());
        let parsed = parse_rule_file(
            &upsert.path,
            "00-foot.toml".to_owned(),
            RuleSourceLayer::User,
        )
        .expect("parse");
        assert!(parsed.config.matcher.has_criterion());
        assert!(parsed.config.placement.is_some());

        let cleared = clear_transparency_rule(&dirs, &user_dir, "foot-glass").expect("clear");
        assert_eq!(cleared.path, user_dir.join("00-foot.toml"));
        assert_eq!(cleared.kind, RuleMutationKind::WroteUserFile);
        assert!(!user_dir.join("foot-glass.toml").exists());
        let after_clear = parse_rule_file(
            &cleared.path,
            "00-foot.toml".to_owned(),
            RuleSourceLayer::User,
        )
        .expect("parse after clear");
        assert!(after_clear.config.transparency.is_none());
        assert!(after_clear.config.placement.is_some());

        let suppressed = suppress_rule(&dirs, &user_dir, "foot-glass").expect("suppress");
        assert_eq!(suppressed.path, user_dir.join("00-foot.toml"));
        assert_eq!(suppressed.kind, RuleMutationKind::SuppressedSystemRule);
        let after_suppress = parse_rule_file(
            &suppressed.path,
            "00-foot.toml".to_owned(),
            RuleSourceLayer::User,
        )
        .expect("parse after suppress");
        assert!(!after_suppress.config.rule.enabled);
    }

    #[test]
    fn clear_returns_no_change_when_user_file_has_no_transparency_and_no_system_transparency() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let user_dir = tmp.path().join("user");
        fs::create_dir_all(&user_dir).expect("mkdir");
        let file = user_dir.join("placement-only.toml");
        let original = r#"
[rule]
id = "placement-only"
enabled = true

[match]
app_id = { mode = "exact", value = "mpv" }

[placement]
floating = true
"#;
        fs::write(&file, original).expect("write");

        let outcome =
            clear_transparency_rule(std::slice::from_ref(&user_dir), &user_dir, "placement-only")
                .expect("clear");
        assert_eq!(outcome.kind, RuleMutationKind::NoChange);
        assert_eq!(outcome.path, file);
        assert_eq!(fs::read_to_string(&file).expect("read"), original);
    }

    #[test]
    fn clear_returns_no_change_when_user_override_lacks_transparency_over_system_rule() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let sys_dir = tmp.path().join("sys");
        let user_dir = tmp.path().join("user");
        fs::create_dir_all(&sys_dir).expect("mkdir sys");
        fs::create_dir_all(&user_dir).expect("mkdir user");
        let sys_rule = r#"
[rule]
id = "shadowed"
enabled = true

[match]
app_id = { mode = "exact", value = "kitty" }

[placement]
floating = true

[transparency]
mode = "compositor"
opacity = 0.8
"#;
        fs::write(sys_dir.join("shadowed.toml"), sys_rule).expect("write sys");
        let user_placement = r#"
[rule]
id = "shadowed"
enabled = true

[match]
app_id = { mode = "exact", value = "kitty" }

[placement]
floating = false
"#;
        let user_file = user_dir.join("shadowed.toml");
        fs::write(&user_file, user_placement).expect("write user");
        let dirs = vec![sys_dir.clone(), user_dir.clone()];

        let outcome = clear_transparency_rule(&dirs, &user_dir, "shadowed").expect("clear");
        assert_eq!(outcome.kind, RuleMutationKind::NoChange);
        assert_eq!(outcome.path, user_file);
        assert_eq!(
            fs::read_to_string(&user_file).expect("read"),
            user_placement
        );

        let sys_only = r#"
[rule]
id = "suppressed"
enabled = true

[match]
app_id = { mode = "exact", value = "foot" }

[transparency]
mode = "native"
blur = true
"#;
        fs::write(sys_dir.join("suppressed.toml"), sys_only).expect("write sys only");
        let first = clear_transparency_rule(&dirs, &user_dir, "suppressed").expect("first clear");
        assert_eq!(first.kind, RuleMutationKind::SuppressedSystemRule);
        let suppressed_content = fs::read_to_string(&first.path).expect("read suppressed");
        let second = clear_transparency_rule(&dirs, &user_dir, "suppressed").expect("second clear");
        assert_eq!(second.kind, RuleMutationKind::NoChange);
        assert_eq!(
            fs::read_to_string(&second.path).expect("read suppressed again"),
            suppressed_content
        );
    }
}
