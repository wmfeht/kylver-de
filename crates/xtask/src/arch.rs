// SPDX-License-Identifier: MIT

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use clap::{Args, ValueEnum};

use crate::EnvPaths;
use crate::verify::ARCH_PKGNAME;

mod plan;
mod sha256;
mod spec;
mod tarball;
mod version;

pub use sha256::{Sha256, sha256_bytes, sha256_file};
pub use spec::*;
pub use version::{
    derive_arch_pkgver, read_workspace_version, sanitize_cargo_version_for_arch,
    validate_arch_pkgver,
};

pub fn validate_arch_repo_name(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("invalid `--repo-name`: must not be empty");
    }
    if let Some(first) = name.chars().next()
        && !first.is_ascii_alphanumeric()
    {
        bail!("invalid `--repo-name` `{name}`: must start with an ASCII alphanumeric character");
    }
    for ch in name.chars() {
        if !(ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-')) {
            bail!(
                "invalid `--repo-name` `{name}`: disallowed character `{ch}` (allowed: [A-Za-z0-9._-])"
            );
        }
    }
    Ok(())
}

// CLI Arguments & Injectable Runner

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum ArchSourceMode {
    #[default]
    Worktree,
    GitArchive,
}

impl ArchSourceMode {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Worktree => "worktree",
            Self::GitArchive => "git-archive",
        }
    }
}

#[derive(Debug, Clone, Args)]
pub struct PkgArchArgs {
    #[arg(long, value_name = "DIR")]
    pub out_dir: Option<PathBuf>,

    #[arg(long, value_enum, default_value_t = ArchSourceMode::Worktree)]
    pub source_mode: ArchSourceMode,

    #[arg(long, value_name = "VER")]
    pub pkgver: Option<String>,

    #[arg(long, value_name = "N", default_value_t = ARCH_CANONICAL_PKGREL)]
    pub pkgrel: u32,

    #[arg(long, conflicts_with = "makepkg")]
    pub stage_only: bool,

    #[arg(long, conflicts_with = "stage_only")]
    pub makepkg: bool,

    #[arg(long, requires = "makepkg")]
    pub nocheck: bool,

    #[arg(long, requires = "makepkg")]
    pub cleanbuild: bool,

    #[arg(long, requires = "makepkg")]
    pub syncdeps: bool,

    #[arg(long, requires = "makepkg", conflicts_with = "stage_only")]
    pub fast: bool,

    #[arg(long, value_name = "NAME")]
    pub repo_name: Option<String>,

    #[arg(long)]
    pub dry_run: bool,

    #[arg(long, value_name = "DIR")]
    pub repo_root: Option<PathBuf>,
}

pub trait ArchToolRunner {
    fn run_makepkg(&mut self, work_dir: &Path, args: &[&str]) -> Result<()>;

    fn run_makepkg_with_env(
        &mut self,
        work_dir: &Path,
        args: &[&str],
        _env: &[(&str, Option<&str>)],
    ) -> Result<()> {
        self.run_makepkg(work_dir, args)
    }

    fn run_repo_add(&mut self, db_path: &Path, packages: &[PathBuf]) -> Result<()>;
}

#[derive(Debug, Default)]
pub struct ProcessArchToolRunner;

impl ProcessArchToolRunner {
    fn apply_env_overrides(cmd: &mut Command, env: &[(&str, Option<&str>)]) {
        for (key, value) in env {
            match value {
                Some(val) => {
                    cmd.env(key, val);
                }
                None => {
                    cmd.env_remove(key);
                }
            }
        }
    }

    fn spawn_makepkg(work_dir: &Path, args: &[&str], env: &[(&str, Option<&str>)]) -> Result<()> {
        let mut cmd = Command::new("makepkg");
        cmd.current_dir(work_dir)
            .env("PKGDEST", work_dir)
            // Keep standalone makepkg builds isolated from mise's local mold linker flags.
            .env_remove("CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS")
            .env_remove("CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS")
            .args(args);
        Self::apply_env_overrides(&mut cmd, env);
        let status = match cmd.status() {
            Ok(status) => status,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                bail!(
                    "`makepkg` not found on PATH; run on Arch Linux, pass `--stage-only`, or use `mise run pkg:arch:container`"
                );
            }
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "spawn `makepkg {}` in {}",
                        args.join(" "),
                        work_dir.display()
                    )
                });
            }
        };
        if !status.success() {
            bail!(
                "`makepkg {}` exited with status {}",
                args.join(" "),
                format_exit_status(status.code())
            );
        }
        Ok(())
    }
}

impl ArchToolRunner for ProcessArchToolRunner {
    fn run_makepkg(&mut self, work_dir: &Path, args: &[&str]) -> Result<()> {
        Self::spawn_makepkg(work_dir, args, &[])
    }

    fn run_makepkg_with_env(
        &mut self,
        work_dir: &Path,
        args: &[&str],
        env: &[(&str, Option<&str>)],
    ) -> Result<()> {
        Self::spawn_makepkg(work_dir, args, env)
    }

    fn run_repo_add(&mut self, db_path: &Path, packages: &[PathBuf]) -> Result<()> {
        let status = match Command::new("repo-add")
            .arg(db_path)
            .args(packages)
            .status()
        {
            Ok(status) => status,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                bail!(
                    "`repo-add` not found on PATH; install Arch `pacman` tools or use `mise run pkg:arch:container`"
                );
            }
            Err(err) => {
                return Err(err).with_context(|| format!("spawn `repo-add {}`", db_path.display()));
            }
        };
        if !status.success() {
            bail!(
                "`repo-add {}` exited with status {}",
                db_path.display(),
                format_exit_status(status.code())
            );
        }
        Ok(())
    }
}

fn format_exit_status(code: Option<i32>) -> String {
    code.map_or_else(|| "signal".to_owned(), |c| c.to_string())
}

// Execution Entry Points

pub fn run_pkg_arch(args: &PkgArchArgs, env_paths: &EnvPaths, out: &mut dyn Write) -> Result<()> {
    let mut runner = ProcessArchToolRunner;
    run_pkg_arch_with_runner(args, env_paths, &mut runner, out)
}

pub fn run_pkg_arch_with_runner(
    args: &PkgArchArgs,
    env_paths: &EnvPaths,
    runner: &mut dyn ArchToolRunner,
    out: &mut dyn Write,
) -> Result<()> {
    let plan = plan::PackagePlan::resolve(args, env_paths)?;
    if args.dry_run {
        return plan.dry_run(out);
    }
    plan.stage(out)?;
    plan.run_tools(runner, out)
}

fn resolve_absolute_path(path: &Path) -> Result<PathBuf> {
    if let Ok(canon) = fs::canonicalize(path) {
        return Ok(canon);
    }

    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .context("resolve current working directory")?
            .join(path)
    };

    // Walk up until we find an existing ancestor to canonicalize (handles symlinks like
    // `/var -> /private/var` or temp dirs when the leaf directory has not yet been created).
    let mut tail = Vec::new();
    let mut cursor = abs.as_path();
    while !cursor.exists() {
        if let Some(name) = cursor.file_name() {
            tail.push(name.to_os_string());
        } else {
            break;
        }
        match cursor.parent() {
            Some(parent) => cursor = parent,
            None => break,
        }
    }

    let mut base = fs::canonicalize(cursor).unwrap_or_else(|_| normalize_components(cursor));
    for segment in tail.into_iter().rev() {
        base.push(segment);
    }
    Ok(normalize_components(&base))
}

fn normalize_components(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

// Built Package Discovery

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ParsedPacmanPkgName<'a> {
    pkgname: &'a str,
    pkgver: &'a str,
    pkgrel: &'a str,
    arch: &'a str,
}

fn find_built_packages(out_dir: &Path, exact_ver: Option<(&str, u32)>) -> Result<Vec<PathBuf>> {
    let entries = fs::read_dir(out_dir)
        .with_context(|| format!("read Arch output directory {}", out_dir.display()))?;

    let expected = exact_ver.map(|(ver, rel)| (ver, rel.to_string()));
    let mut matches = Vec::new();
    for entry in entries {
        let entry = entry
            .with_context(|| format!("iterate Arch output directory {}", out_dir.display()))?;
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.file_type().is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if matches_package(&name, expected.as_ref()) {
            matches.push(path);
        }
    }

    matches.sort();
    Ok(matches)
}

fn matches_package(name: &str, expected: Option<&(&str, String)>) -> bool {
    let Some(parsed) = parse_pacman_pkg_filename(name) else {
        return false;
    };
    if parsed.pkgname != ARCH_PKGNAME {
        return false;
    }
    expected.is_none_or(|(ver, rel)| parsed.pkgver == *ver && parsed.pkgrel == rel)
}

fn strip_pacman_pkg_ext(name: &str) -> Option<&str> {
    if name.ends_with(".sig") {
        return None;
    }
    let (stem, ext) = name.rsplit_once(".pkg.tar")?;
    if stem.is_empty()
        || !matches!(
            ext,
            "" | ".zst" | ".xz" | ".gz" | ".bz2" | ".lz4" | ".lzo" | ".lz" | ".Z"
        )
    {
        return None;
    }
    Some(stem)
}

fn is_valid_pacman_pkgrel(pkgrel: &str) -> bool {
    let mut parts = pkgrel.split('.');
    let Some(first) = parts.next() else {
        return false;
    };
    if first.is_empty() || !first.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    parts.all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

fn is_valid_pacman_arch(arch: &str) -> bool {
    let Some(first) = arch.bytes().next() else {
        return false;
    };
    first.is_ascii_alphabetic() && arch.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn parse_pacman_pkg_filename(name: &str) -> Option<ParsedPacmanPkgName<'_>> {
    let stem = strip_pacman_pkg_ext(name)?;
    let mut parts = stem.rsplitn(4, '-');
    let arch = parts.next()?;
    let pkgrel = parts.next()?;
    let pkgver = parts.next()?;
    let pkgname = parts.next()?;

    if pkgname.is_empty() || !is_valid_pacman_arch(arch) {
        return None;
    }
    if !is_valid_pacman_pkgrel(pkgrel) {
        return None;
    }
    validate_arch_pkgver(pkgver).ok()?;

    Some(ParsedPacmanPkgName {
        pkgname,
        pkgver,
        pkgrel,
        arch,
    })
}

// Unit Tests

#[cfg(test)]
mod tests {
    use super::tarball::should_exclude_worktree_path;
    use super::version::parse_workspace_version_from_cargo_toml;
    use super::*;
    use crate::verify::REQUIRED_ARCH_DEPENDS;

    #[test]
    fn sha256_matches_official_nist_fips_180_4_vectors() {
        // Empty string
        assert_eq!(
            sha256_bytes(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        // "abc"
        assert_eq!(
            sha256_bytes(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // 56-byte exact block-padding wrap boundary (448 bits)
        assert_eq!(
            sha256_bytes(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        // Exact 64-byte single block (512 bits)
        assert_eq!(
            sha256_bytes(&[b'a'; 64]),
            "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb"
        );
        // 112-byte multi-block NIST vector
        assert_eq!(
            sha256_bytes(
                b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmno\
                  ijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu"
            ),
            "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1"
        );
        // 1,000,000 repetitions of 'a'
        let million_a = vec![b'a'; 1_000_000];
        assert_eq!(
            sha256_bytes(&million_a),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn sha256_streaming_chunks_and_file_match_single_shot() {
        let payload: Vec<u8> = (0..10_000usize)
            .map(|i| ((i * 31 + 7) % 256) as u8)
            .collect();
        let expected = sha256_bytes(&payload);

        for chunk_size in [1usize, 3, 7, 55, 56, 63, 64, 65, 128, 1024] {
            let mut hasher = Sha256::new();
            for chunk in payload.chunks(chunk_size) {
                hasher.update(chunk);
            }
            assert_eq!(
                hasher.finalize_hex(),
                expected,
                "streaming mismatch for chunk_size={chunk_size}"
            );
        }

        let temp = tempfile::tempdir().expect("tempdir");
        let file_path = temp.path().join("blob.bin");
        fs::write(&file_path, &payload).expect("write test file");
        let file_hash = sha256_file(&file_path).expect("hash file");
        assert_eq!(file_hash, expected);
    }

    #[test]
    fn pkgver_validation_accepts_valid_and_rejects_invalid_arch_versions() {
        for valid in [
            "0.1.0",
            "0.1.0.r42.g1a2b3c4",
            "0.1.0.r0.gabcdef1",
            "1.2.3+git_4",
            "20261213",
        ] {
            validate_arch_pkgver(valid)
                .unwrap_or_else(|err| panic!("expected `{valid}` to be valid: {err}"));
        }

        for invalid in [
            "",
            ".0.1.0",
            "-0.1.0",
            "_0.1.0",
            "+0.1.0",
            "0.1.0-1",
            "0.1.0-rc1",
            "0.1.0 beta",
            "0.1:0",
            "0.1/0",
            "0.1.0\nfoo",
            "0.1.0;rm",
        ] {
            assert!(
                validate_arch_pkgver(invalid).is_err(),
                "expected `{invalid}` to be rejected"
            );
        }
    }

    #[test]
    fn sanitize_cargo_version_converts_hyphens_and_strips_disallowed_chars() {
        assert_eq!(
            sanitize_cargo_version_for_arch("0.1.0").expect("sanitize 0.1.0"),
            "0.1.0"
        );
        assert_eq!(
            sanitize_cargo_version_for_arch("0.2.0-rc.1").expect("sanitize prerelease"),
            "0.2.0rc.1"
        );
        assert_eq!(
            sanitize_cargo_version_for_arch("v0.2.0-nightly.20260901.2").expect("sanitize nightly"),
            "0.2.0a0nightly.20260901.2"
        );
        assert_eq!(
            sanitize_cargo_version_for_arch("1.2.3-alpha--2+meta").expect("sanitize complex"),
            "1.2.3alpha.2+meta"
        );
    }

    #[test]
    fn repo_name_validation_rejects_traversal_and_flags() {
        assert!(validate_arch_repo_name("kylver-local").is_ok());
        assert!(validate_arch_repo_name("kylver_test.1").is_ok());
        for bad in ["", "-rf", ".hidden", "../escape", "a/b", "repo name"] {
            assert!(
                validate_arch_repo_name(bad).is_err(),
                "expected `{bad}` to be rejected"
            );
        }
    }

    #[test]
    fn parse_workspace_version_ignores_dependency_versions() {
        let sample = r#"
[workspace]
members = ["crates/xtask"]

[workspace.package]
version = "0.2.5"
edition = "2024"

[workspace.dependencies]
anyhow = { version = "1.0" }
"#;
        assert_eq!(
            parse_workspace_version_from_cargo_toml(sample).expect("parse version"),
            "0.2.5"
        );
    }

    #[test]
    fn canonical_depends_covers_every_required_verify_arch_depend() {
        for required in REQUIRED_ARCH_DEPENDS {
            assert!(
                ARCH_DEPENDS.contains(required),
                "ARCH_DEPENDS missing required dependency `{required}` from verify::REQUIRED_ARCH_DEPENDS"
            );
        }
    }

    #[test]
    fn pacman_pkg_filename_parser_strictly_validates_components() {
        assert_eq!(
            parse_pacman_pkg_filename("kylver-de-0.1.0-1-x86_64.pkg.tar.zst"),
            Some(ParsedPacmanPkgName {
                pkgname: "kylver-de",
                pkgver: "0.1.0",
                pkgrel: "1",
                arch: "x86_64",
            })
        );
        assert_eq!(
            parse_pacman_pkg_filename("kylver-de-0.1.0.r42.g1234abc-1.1-aarch64.pkg.tar.xz"),
            Some(ParsedPacmanPkgName {
                pkgname: "kylver-de",
                pkgver: "0.1.0.r42.g1234abc",
                pkgrel: "1.1",
                arch: "aarch64",
            })
        );
        assert_eq!(
            parse_pacman_pkg_filename("kylver-de-0.1.0-1-x86_64.pkg.tar.gz")
                .map(|parsed| parsed.pkgname),
            Some("kylver-de")
        );
        assert_eq!(
            parse_pacman_pkg_filename("kylver-de-0.1.0-1-x86_64.pkg.tar")
                .map(|parsed| parsed.pkgname),
            Some("kylver-de")
        );

        // Distinct package names (such as -git or -debug) parse to their real pkgname and therefore
        // never match `ARCH_PKGNAME` (`kylver-de`).
        assert_eq!(
            parse_pacman_pkg_filename("kylver-de-git-0.1.0-1-x86_64.pkg.tar.zst")
                .map(|parsed| parsed.pkgname),
            Some("kylver-de-git")
        );
        assert_eq!(
            parse_pacman_pkg_filename("kylver-de-debug-0.1.0-1-x86_64.pkg.tar.zst")
                .map(|parsed| parsed.pkgname),
            Some("kylver-de-debug")
        );

        // Signatures, source tarballs, repo DBs, and malformed arch/pkgrel tails are rejected.
        for rejected in [
            "kylver-de-0.1.0-1-x86_64.pkg.tar.zst.sig",
            "kylver-de-0.1.0.tar.gz",
            "kylver-local.db.tar.gz",
            "kylver-de-0.1.0-1-x86_64-extra.pkg.tar.zst",
            "kylver-de-0.1.0-1-x86-64.pkg.tar.zst",
            "kylver-de-0.1.0-abc-x86_64.pkg.tar.zst",
            "kylver-de-0.1.0-1-1234.pkg.tar.zst",
            "-0.1.0-1-x86_64.pkg.tar.zst",
        ] {
            assert!(
                parse_pacman_pkg_filename(rejected).is_none(),
                "expected `{rejected}` to be rejected"
            );
        }
    }

    #[test]
    fn worktree_exclusion_filters_git_target_and_nested_out_dir() {
        assert!(should_exclude_worktree_path(".git/HEAD", None));
        assert!(should_exclude_worktree_path("target/debug/kylver", None));
        assert!(should_exclude_worktree_path(
            "custom-stage/PKGBUILD",
            Some("custom-stage")
        ));
        assert!(!should_exclude_worktree_path(
            "custom-stage-other/file.txt",
            Some("custom-stage")
        ));
        assert!(!should_exclude_worktree_path(
            "Cargo.toml",
            Some("custom-stage")
        ));
    }
}
