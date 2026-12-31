// SPDX-License-Identifier: MIT

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};

use super::detect::join_root;
use super::render::has_sddm_autologin_section;

const MANIFEST_FILENAME: &str = "manifest.tsv";
const DEFAULT_CONFIG_MODE: u32 = 0o644;
static NEXT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BackupKind {
    Modified { backup_rel: String },
    Created,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BackupEntry {
    pub(crate) kind: BackupKind,
    pub(crate) rel_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RestoreManagerReport {
    pub(crate) manager: String,
    pub(crate) found_manifest: bool,
    pub(crate) restored: Vec<PathBuf>,
    pub(crate) removed: Vec<PathBuf>,
    pub(crate) warnings: Vec<String>,
    pub(crate) dry_run: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct BackupStore {
    manager: &'static str,
    root: PathBuf,
    state_dir: PathBuf,
    backup_dir: PathBuf,
    manifest_path: PathBuf,
    allowed_prefixes: &'static [&'static str],
}

impl BackupStore {
    pub(crate) fn sddm(root: PathBuf, state_dir: PathBuf) -> Self {
        let backup_dir = state_dir.join("sddm-backup");
        let manifest_path = backup_dir.join(MANIFEST_FILENAME);
        Self {
            manager: "sddm",
            root,
            state_dir,
            backup_dir,
            manifest_path,
            allowed_prefixes: &["/etc/sddm.conf", "/etc/sddm.conf.d/"],
        }
    }

    pub(crate) fn greetd(root: PathBuf, state_dir: PathBuf) -> Self {
        let backup_dir = state_dir.join("greetd-backup");
        let manifest_path = backup_dir.join(MANIFEST_FILENAME);
        Self {
            manager: "greetd",
            root,
            state_dir,
            backup_dir,
            manifest_path,
            allowed_prefixes: &["/etc/greetd/"],
        }
    }

    pub(crate) fn backup_dir(&self) -> &Path {
        &self.backup_dir
    }

    pub(crate) fn manifest_path(&self) -> &Path {
        &self.manifest_path
    }

    pub(crate) fn backup_file_for(&self, rel_path: &str) -> PathBuf {
        self.backup_dir
            .join("files")
            .join(rel_path.trim_start_matches('/'))
    }

    pub(crate) fn has_manifest(&self) -> bool {
        self.manifest_path.is_file()
    }

    pub(crate) fn load_entries(&self) -> Result<Vec<BackupEntry>> {
        if !self.manifest_path.exists() {
            return Ok(Vec::new());
        }
        let raw = fs::read_to_string(&self.manifest_path)
            .with_context(|| format!("failed to read {}", self.manifest_path.display()))?;
        let mut entries = Vec::new();
        for (idx, line) in raw.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let entry = parse_manifest_line(line, self.allowed_prefixes).with_context(|| {
                format!(
                    "invalid manifest entry on line {} of {}",
                    idx + 1,
                    self.manifest_path.display()
                )
            })?;
            entries.push(entry);
        }
        Ok(entries)
    }

    pub(crate) fn modified_sddm_paths_with_autologin(&self) -> Result<Vec<(String, PathBuf)>> {
        let mut paths = Vec::new();
        for entry in self.load_entries()? {
            let BackupKind::Modified { backup_rel } = entry.kind else {
                continue;
            };
            let backup_file = self.backup_dir.join(&backup_rel);
            let Ok(content) = fs::read_to_string(&backup_file) else {
                continue;
            };
            if has_sddm_autologin_section(&content) {
                let abs = join_root(&self.root, &entry.rel_path);
                paths.push((entry.rel_path, abs));
            }
        }
        Ok(paths)
    }

    pub(crate) fn backup_once(&self, abs_target: &Path, rel_path: &str) -> Result<BackupEntry> {
        validate_rel_path(rel_path, self.allowed_prefixes)?;
        let mut entries = self.load_entries()?;
        if let Some(existing) = entries.iter().find(|entry| entry.rel_path == rel_path) {
            return Ok(existing.clone());
        }

        let entry = match fs::symlink_metadata(abs_target) {
            Ok(meta) => {
                if !meta.file_type().is_file() {
                    bail!(
                        "refusing to back up non-regular file {}",
                        abs_target.display()
                    );
                }
                let bytes = fs::read(abs_target)
                    .with_context(|| format!("failed to read {}", abs_target.display()))?;
                let mode = meta.permissions().mode() & 0o777;
                let backup_file = self.backup_file_for(rel_path);
                atomic_write(&backup_file, &bytes, mode)?;
                BackupEntry {
                    kind: BackupKind::Modified {
                        backup_rel: format!("files{rel_path}"),
                    },
                    rel_path: rel_path.to_owned(),
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => BackupEntry {
                kind: BackupKind::Created,
                rel_path: rel_path.to_owned(),
            },
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("failed to inspect {}", abs_target.display()));
            }
        };

        entries.push(entry.clone());
        let rendered = render_manifest(&entries);
        atomic_write(
            &self.manifest_path,
            rendered.as_bytes(),
            DEFAULT_CONFIG_MODE,
        )?;
        Ok(entry)
    }

    pub(crate) fn original_or_current_text(
        &self,
        abs_target: &Path,
        rel_path: &str,
    ) -> Result<String> {
        let backup_file = self.backup_file_for(rel_path);
        let source = if backup_file.is_file() {
            backup_file.as_path()
        } else {
            abs_target
        };
        fs::read_to_string(source).with_context(|| format!("failed to read {}", source.display()))
    }

    pub(crate) fn restore(&self, dry_run: bool) -> Result<RestoreManagerReport> {
        let mut report = RestoreManagerReport {
            manager: self.manager.to_owned(),
            found_manifest: self.manifest_path.is_file(),
            restored: Vec::new(),
            removed: Vec::new(),
            warnings: Vec::new(),
            dry_run,
        };
        if !report.found_manifest {
            return Ok(report);
        }

        let entries = self.load_entries()?;
        let mut complete = true;
        for entry in &entries {
            let abs_target = join_root(&self.root, &entry.rel_path);
            match &entry.kind {
                BackupKind::Modified { backup_rel } => {
                    let backup_file = self.backup_dir.join(backup_rel);
                    if !backup_file.is_file() {
                        complete = false;
                        report.warnings.push(format!(
                            "backup file missing for {}: {}",
                            abs_target.display(),
                            backup_file.display()
                        ));
                        continue;
                    }
                    if !dry_run {
                        let meta = fs::symlink_metadata(&backup_file).with_context(|| {
                            format!("failed to inspect backup {}", backup_file.display())
                        })?;
                        if !meta.file_type().is_file() {
                            complete = false;
                            report.warnings.push(format!(
                                "backup entry is not a regular file: {}",
                                backup_file.display()
                            ));
                            continue;
                        }
                        let bytes = fs::read(&backup_file).with_context(|| {
                            format!("failed to read backup {}", backup_file.display())
                        })?;
                        let mode = meta.permissions().mode() & 0o777;
                        atomic_write(&abs_target, &bytes, mode)?;
                    }
                    report.restored.push(abs_target);
                }
                BackupKind::Created => {
                    if abs_target.exists() {
                        if !dry_run {
                            match fs::remove_file(&abs_target) {
                                Ok(()) => {}
                                Err(err) if err.kind() == ErrorKind::NotFound => {}
                                Err(err) => {
                                    return Err(err).with_context(|| {
                                        format!("failed to remove {}", abs_target.display())
                                    });
                                }
                            }
                        }
                        report.removed.push(abs_target);
                    }
                }
            }
        }

        if complete && !dry_run {
            fs::remove_dir_all(&self.backup_dir).with_context(|| {
                format!(
                    "failed to remove backup directory {}",
                    self.backup_dir.display()
                )
            })?;
            // Only removes state_dir when empty so sibling manifests/state remain intact.
            let _ = fs::remove_dir(&self.state_dir);
        }

        Ok(report)
    }
}

pub(crate) fn atomic_write(path: &Path, content: &[u8], mode: u32) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .with_context(|| format!("path has no parent directory: {}", path.display()))?;
    fs::create_dir_all(parent)
        .with_context(|| format!("failed to create directory {}", parent.display()))?;

    let seq = NEXT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("tmp");
    let tmp = parent.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));

    let write_res = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&tmp)?;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        file.write_all(content)?;
        file.sync_all()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err).with_context(|| format!("failed to write {}", tmp.display()));
    }

    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err).with_context(|| format!("failed to replace {}", path.display()));
    }

    if let Ok(dir) = fs::File::open(parent) {
        let _ = dir.sync_all();
    }
    Ok(())
}

fn parse_manifest_line(line: &str, allowed_prefixes: &[&str]) -> Result<BackupEntry> {
    let mut parts = line.split('\t');
    let kind = parts.next().context("missing entry kind")?;
    let rel_path = parts.next().context("missing target path")?;
    let backup_rel = parts.next().context("missing backup path")?;
    if parts.next().is_some() {
        bail!("unexpected extra tab-separated fields");
    }

    validate_rel_path(rel_path, allowed_prefixes)?;
    let kind = match kind {
        "modified" => {
            validate_backup_rel(backup_rel)?;
            BackupKind::Modified {
                backup_rel: backup_rel.to_owned(),
            }
        }
        "created" => {
            if backup_rel != "-" {
                bail!("expected `-` backup field for created entry, got `{backup_rel}`");
            }
            BackupKind::Created
        }
        other => bail!("unknown entry kind `{other}`"),
    };

    Ok(BackupEntry {
        kind,
        rel_path: rel_path.to_owned(),
    })
}

fn validate_rel_path(rel_path: &str, allowed_prefixes: &[&str]) -> Result<()> {
    if !rel_path.starts_with('/') || rel_path.contains('\0') {
        bail!("unsafe target path `{rel_path}`");
    }
    let path = Path::new(rel_path);
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
    {
        bail!("target path must not contain relative segments: `{rel_path}`");
    }
    let allowed = allowed_prefixes.iter().any(|prefix| {
        if prefix.ends_with('/') {
            rel_path.starts_with(prefix)
        } else {
            rel_path == *prefix
        }
    });
    if !allowed {
        bail!("target path `{rel_path}` is outside managed login-manager config paths");
    }
    Ok(())
}

fn validate_backup_rel(backup_rel: &str) -> Result<()> {
    if !backup_rel.starts_with("files/") || backup_rel.contains('\0') {
        bail!("unsafe backup path `{backup_rel}`");
    }
    let path = Path::new(backup_rel);
    if path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
    {
        bail!("backup path must stay under backup directory: `{backup_rel}`");
    }
    Ok(())
}

fn render_manifest(entries: &[BackupEntry]) -> String {
    let mut out = String::new();
    for entry in entries {
        match &entry.kind {
            BackupKind::Modified { backup_rel } => {
                out.push_str("modified\t");
                out.push_str(&entry.rel_path);
                out.push('\t');
                out.push_str(backup_rel);
                out.push('\n');
            }
            BackupKind::Created => {
                out.push_str("created\t");
                out.push_str(&entry.rel_path);
                out.push_str("\t-\n");
            }
        }
    }
    out
}
