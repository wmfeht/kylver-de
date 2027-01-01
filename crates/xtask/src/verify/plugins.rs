// SPDX-License-Identifier: MIT

use crate::resolve_repo_root;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SyncManifestAssets {
    pub(super) entry: Option<String>,
    pub(super) templates: Vec<String>,
}

impl SyncManifestAssets {
    pub(super) fn default_entry(default: &str) -> Self {
        Self {
            entry: Some(default.to_owned()),
            templates: Vec::new(),
        }
    }
}

#[derive(Default)]
struct Quotes {
    quote: Option<char>,
    escaped: bool,
}

impl Quotes {
    fn outside(&mut self, ch: char) -> bool {
        match (self.quote, ch) {
            _ if self.escaped => self.escaped = false,
            (Some('"'), '\\') => self.escaped = true,
            (Some(q), c) if q == c => self.quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"') => self.quote = Some(ch),
            (None, _) => return true,
        }
        false
    }
}

fn unquoted(raw: &str, target: char) -> Option<usize> {
    let mut quotes = Quotes::default();
    raw.find(|ch| quotes.outside(ch) && ch == target)
}

fn without_comment(raw: &str) -> &str {
    unquoted(raw, '#').map_or(raw, |idx| &raw[..idx]).trim()
}

fn unquote_toml_string(raw: &str) -> Option<&str> {
    raw.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
}

fn invalid_spelling(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.is_empty()
        || trimmed != raw
        || raw.contains('\0')
        || raw.contains('\\')
        || raw.starts_with('/')
        || raw.ends_with('/')
        || raw.contains("//")
}

fn canonical_relative(raw: &str) -> bool {
    let path = Path::new(raw);
    let has_disallowed_component = path.components().any(|c| {
        matches!(
            c,
            std::path::Component::CurDir
                | std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        )
    });
    let has_normal = path
        .components()
        .any(|c| matches!(c, std::path::Component::Normal(_)));

    !invalid_spelling(raw) && !path.is_absolute() && !has_disallowed_component && has_normal
}

struct Manifest<'a> {
    kind_label: &'a str,
    label: &'a str,
    errors: &'a mut Vec<String>,
    entry: Option<Result<&'a str, ()>>,
    pending: Option<String>,
    templates: Option<Vec<String>>,
}

impl<'a> Manifest<'a> {
    fn path(&mut self, field: &str, raw: &str) -> Option<String> {
        if canonical_relative(raw) {
            return Some(raw.to_owned());
        }
        let kind_label = self.kind_label;
        let label = self.label;
        self.errors.push(format!("{label}: {kind_label} manifest `{field}` path `{raw}` must be a canonical relative path inside the plugin directory"));
        None
    }

    fn read_entry(&mut self, value: &'a str) {
        self.entry = Some(match unquote_toml_string(value) {
            Some(val) if !val.trim().is_empty() => Ok(val),
            _ => {
                self.errors
                    .push(format!("{}: invalid `entry` value `{value}`", self.label));
                Err(())
            }
        });
    }

    fn template(&mut self, item: &str) -> Option<String> {
        let item = item.trim();
        if item.is_empty() {
            return None;
        }
        match unquote_toml_string(item) {
            Some(val) => self.path("templates", val),
            None => {
                self.errors.push(format!(
                    "{}: invalid non-string `templates` entry `{item}`",
                    self.label
                ));
                None
            }
        }
    }

    fn array(&mut self, raw: &str) -> Vec<String> {
        let trimmed = raw.trim();
        let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
            self.errors.push(format!(
                "{}: invalid `templates` array `{trimmed}`",
                self.label
            ));
            return Vec::new();
        };
        let mut quotes = Quotes::default();
        inner
            .split(|ch| quotes.outside(ch) && ch == ',')
            .filter_map(|item| self.template(item))
            .collect()
    }

    fn begin_templates(&mut self, value: &str) {
        if !value.starts_with('[') {
            self.errors.push(format!(
                "{}: `templates` must be a TOML array of strings, found `{value}`",
                self.label
            ));
            self.templates = Some(Vec::new());
        } else if unquoted(value, ']').is_some() {
            self.templates = Some(self.array(value));
        } else {
            self.pending = Some(value.to_owned());
        }
    }

    fn continue_templates(&mut self, mut buf: String, line: &str) {
        let cleaned = without_comment(line);
        if !cleaned.is_empty() {
            buf.push(' ');
            buf.push_str(cleaned);
        }
        if unquoted(cleaned, ']').is_some() {
            self.templates = Some(self.array(&buf));
        } else {
            self.pending = Some(buf);
        }
    }

    fn read_root(&mut self, content: &'a str) {
        for line in content.lines() {
            if let Some(buf) = self.pending.take() {
                self.continue_templates(buf, line);
                continue;
            }
            let trimmed = line.trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                break;
            }
            if let Some((key, value)) = trimmed.split_once('=') {
                self.field(key.trim(), without_comment(value));
            }
        }
    }

    fn field(&mut self, key: &str, value: &'a str) {
        match key {
            "entry" if self.entry.is_none() => self.read_entry(value),
            "templates" if self.templates.is_none() => self.begin_templates(value),
            _ => {}
        }
    }

    fn finish(mut self, default_entry: &str) -> SyncManifestAssets {
        if self.pending.is_some() {
            self.errors
                .push(format!("{}: unterminated `templates` array", self.label));
        }
        let entry = self
            .entry
            .unwrap_or(Ok(default_entry))
            .ok()
            .and_then(|raw| self.path("entry", raw));
        SyncManifestAssets {
            entry,
            templates: self.templates.unwrap_or_default(),
        }
    }
}

pub(super) fn parse_plugin_manifest_assets(
    kind_label: &str,
    label: &str,
    manifest_content: &str,
    default_entry: &str,
    errors: &mut Vec<String>,
) -> SyncManifestAssets {
    let mut manifest = Manifest {
        kind_label,
        label,
        errors,
        entry: None,
        pending: None,
        templates: None,
    };
    manifest.read_root(manifest_content);
    manifest.finish(default_entry)
}

#[derive(Clone, Copy)]
pub(super) enum PluginKind {
    Extension,
    Sync,
    SearchProvider,
}

impl PluginKind {
    pub(super) fn subdir(self) -> &'static str {
        match self {
            Self::Extension => "extensions",
            Self::Sync => "sync",
            Self::SearchProvider => "search_providers",
        }
    }
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Extension => "extension",
            Self::Sync => "sync target",
            Self::SearchProvider => "search provider",
        }
    }
    pub(super) fn default_entry(self) -> &'static str {
        match self {
            Self::Extension => "init.luau",
            Self::Sync => "sync.luau",
            Self::SearchProvider => "init.luau",
        }
    }
    fn root(self, explicit_repo_root: Option<&Path>, errors: &mut Vec<String>) -> Option<PathBuf> {
        let subdir = self.subdir();
        let repo_root = repository(explicit_repo_root, errors)?;
        let pkg_root = repo_root.join(subdir);
        if !pkg_root.is_dir() {
            if explicit_repo_root.is_some() {
                errors.push(format!(
                    "explicit --repo-root is missing {subdir} directory: {}",
                    pkg_root.display()
                ));
            }
            return None;
        }

        Some(pkg_root)
    }
    pub(super) fn expected(
        self,
        explicit_repo_root: Option<&Path>,
        errors: &mut Vec<String>,
    ) -> Option<Vec<String>> {
        let pkg_root = self.root(explicit_repo_root, errors)?;
        let subdir = self.subdir();
        let label = self.label();
        let entries = match fs::read_dir(&pkg_root) {
            Ok(entries) => entries,
            Err(err) => {
                errors.push(format!(
                    "failed to read repository {subdir} directory {}: {err}",
                    pkg_root.display()
                ));
                return None;
            }
        };

        let mut names = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) => {
                    errors.push(format!(
                        "failed to iterate repository {subdir} directory {}: {err}",
                        pkg_root.display()
                    ));
                    continue;
                }
            };
            if let Some(name) = repository_plugin(entry) {
                names.push(name);
            }
        }
        names.sort();

        if names.is_empty() {
            errors.push(format!(
                "no `kylver.*` bundled {label}s discovered under {}",
                pkg_root.display()
            ));
            return None;
        }
        Some(names)
    }
}
fn repository(explicit_repo_root: Option<&Path>, errors: &mut Vec<String>) -> Option<PathBuf> {
    let Some(path) = explicit_repo_root else {
        return resolve_repo_root(None).ok();
    };
    if !path.is_dir() {
        let msg = format!(
            "explicit --repo-root does not exist or is not a directory: {}",
            path.display()
        );
        if !errors.iter().any(|existing| existing == &msg) {
            errors.push(msg);
        }
        return None;
    }
    Some(path.to_path_buf())
}
fn repository_plugin(entry: fs::DirEntry) -> Option<String> {
    let meta = fs::symlink_metadata(entry.path()).ok()?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return None;
    }
    let name = entry.file_name().to_string_lossy().into_owned();
    name.starts_with("kylver.").then_some(name)
}

pub(super) fn merge_plugins(
    mut discovered: BTreeSet<String>,
    expected: Option<&[String]>,
    missing: impl FnOnce() -> String,
    errors: &mut Vec<String>,
) -> BTreeSet<String> {
    if let Some(expected) = expected {
        discovered.extend(expected.iter().cloned());
    } else if discovered.is_empty() {
        errors.push(missing());
    }
    discovered
}
