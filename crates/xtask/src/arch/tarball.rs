// SPDX-License-Identifier: MIT

//! Deterministic worktree and git archive staging.
use super::resolve_absolute_path;
use anyhow::{Context, Result, bail};
use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static ARCH_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn sibling_temp_tarball_path(final_path: &Path) -> Result<PathBuf> {
    let parent = final_path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("tarball path has no parent: {}", final_path.display()))?;
    let stem = final_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("archive");
    let pid = std::process::id();
    let seq = ARCH_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    Ok(parent.join(format!(".{stem}.tmp.{pid}.{seq}")))
}

fn collect_worktree_files(repo_root: &Path, out_dir: &Path) -> Result<Vec<String>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ])
        .output()
        .with_context(|| format!("spawn `git ls-files` in {}", repo_root.display()))?;
    if !output.status.success() {
        bail!(
            "`git ls-files` failed in {}: {}",
            repo_root.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }

    let resolved_repo = resolve_absolute_path(repo_root)?;
    let resolved_out = resolve_absolute_path(out_dir)?;
    let excluded_out_rel = resolved_out
        .strip_prefix(&resolved_repo)
        .ok()
        .map(|rel| rel.to_string_lossy().trim_matches('/').to_owned())
        .filter(|rel| !rel.is_empty());

    let mut files = BTreeSet::new();
    for raw_entry in output.stdout.split(|&b| b == 0) {
        if raw_entry.is_empty() {
            continue;
        }
        let rel = std::str::from_utf8(raw_entry).with_context(|| {
            format!(
                "non-UTF-8 path in `git ls-files` output under {}",
                repo_root.display()
            )
        })?;
        let rel = rel.trim_start_matches("./");
        if should_exclude_worktree_path(rel, excluded_out_rel.as_deref()) {
            continue;
        }

        if is_worktree_source(&repo_root.join(rel)) {
            files.insert(rel.to_owned());
        }
    }

    if files.is_empty() {
        bail!(
            "no source files collected from git working tree at {}",
            repo_root.display()
        );
    }
    Ok(files.into_iter().collect())
}

fn is_worktree_source(path: &Path) -> bool {
    // Skip tracked files deleted in the working tree.
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() || meta.file_type().is_symlink())
}

pub(super) fn should_exclude_worktree_path(rel: &str, excluded_out_rel: Option<&str>) -> bool {
    rel.is_empty()
        || [".git", "target"]
            .into_iter()
            .chain(excluded_out_rel)
            .any(|dir| {
                rel == dir
                    || rel
                        .strip_prefix(dir)
                        .is_some_and(|rest| rest.starts_with('/'))
            })
}

pub(super) fn create_worktree_tarball(
    repo_root: &Path,
    out_dir: &Path,
    tarball_path: &Path,
    prefix_dir: &str,
) -> Result<()> {
    let files = collect_worktree_files(repo_root, out_dir)?;
    let tmp_tarball = sibling_temp_tarball_path(tarball_path)?;
    let mut guard = TempFileGuard::new(tmp_tarball.clone());

    let mut child = spawn_tar(repo_root, prefix_dir, &tmp_tarball, tarball_path)?;
    let mut payload = Vec::new();
    for rel in &files {
        payload.extend_from_slice(rel.as_bytes());
        payload.push(0);
    }

    let mut stdin_pipe = child
        .stdin
        .take()
        .ok_or_else(|| anyhow::anyhow!("failed to capture stdin for `tar`"))?;

    let (write_result, output_result) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || -> std::io::Result<()> {
            stdin_pipe.write_all(&payload)?;
            stdin_pipe.flush()?;
            drop(stdin_pipe);
            Ok(())
        });
        let output = child.wait_with_output();
        let write_res = match writer.join() {
            Ok(res) => res,
            Err(_) => Err(std::io::Error::other("tar stdin writer thread panicked")),
        };
        (write_res, output)
    });

    let output = output_result.context("wait for `tar` process")?;
    if !output.status.success() {
        bail!(
            "`tar` failed creating {}: {}",
            tarball_path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    write_result.context("write NUL-delimited file list to `tar` stdin")?;

    fs::rename(&tmp_tarball, tarball_path).with_context(|| {
        format!(
            "move staged tarball {} -> {}",
            tmp_tarball.display(),
            tarball_path.display()
        )
    })?;
    guard.disarm();
    Ok(())
}

fn spawn_tar(
    repo_root: &Path,
    prefix_dir: &str,
    tmp_tarball: &Path,
    tarball_path: &Path,
) -> Result<Child> {
    let transform = format!("flags=r;s|^|{prefix_dir}/|");
    Command::new("tar")
        .arg("--force-local")
        .arg("--sort=name")
        .arg("--mtime=@0")
        .arg("--owner=0")
        .arg("--group=0")
        .arg("--numeric-owner")
        .arg("--no-recursion")
        .arg(format!("--transform={transform}"))
        .arg("-C")
        .arg(repo_root)
        .arg("--null")
        .arg("-T")
        .arg("-")
        .arg("-I")
        .arg("gzip -n")
        .arg("-cf")
        .arg(tmp_tarball)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| {
            format!(
                "spawn `tar` to build deterministic source tarball {}",
                tarball_path.display()
            )
        })
}

pub(super) fn create_git_archive_tarball(
    repo_root: &Path,
    tarball_path: &Path,
    prefix_dir: &str,
) -> Result<()> {
    let tmp_tarball = sibling_temp_tarball_path(tarball_path)?;
    let mut guard = TempFileGuard::new(tmp_tarball.clone());

    let output = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .arg("archive")
        .arg("--format=tar.gz")
        .arg(format!("--prefix={prefix_dir}/"))
        .arg("-o")
        .arg(&tmp_tarball)
        .arg("HEAD")
        .output()
        .with_context(|| format!("spawn `git archive` in {}", repo_root.display()))?;

    if !output.status.success() {
        bail!(
            "`git archive` failed creating {}: {}",
            tarball_path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }

    fs::rename(&tmp_tarball, tarball_path).with_context(|| {
        format!(
            "move staged git archive {} -> {}",
            tmp_tarball.display(),
            tarball_path.display()
        )
    })?;
    guard.disarm();
    Ok(())
}
