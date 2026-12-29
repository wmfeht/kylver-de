// SPDX-License-Identifier: MIT

use super::tarball::{create_git_archive_tarball, create_worktree_tarball};
use super::{
    ARCH_INSTALL_SCRIPTLET, ArchPackageSpec, ArchSourceMode, ArchToolRunner, PkgArchArgs,
    derive_arch_pkgver, find_built_packages, resolve_absolute_path, sha256_file,
    validate_arch_pkgver, validate_arch_repo_name,
};
use crate::fs_ops::{MODE_DATA_FILE, atomic_write_file};
use crate::verify::{ARCH_PKGNAME, VerifyArchPkgArgs, run_verify_arch_pkg};
use crate::{EnvPaths, resolve_repo_root};
use anyhow::{Context, Result, bail};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub(super) struct PackagePlan<'a> {
    args: &'a PkgArchArgs,
    pkgver: String,
    makepkg_args: Vec<&'static str>,
    cargo_target_dir: Option<PathBuf>,
    repo_root: PathBuf,
    out_dir: PathBuf,
    install_src_path: PathBuf,
    tarball_path: PathBuf,
    pkgbuild_path: PathBuf,
    srcinfo_path: PathBuf,
    install_dst_path: PathBuf,
}

impl<'a> PackagePlan<'a> {
    pub(super) fn resolve(args: &'a PkgArchArgs, env_paths: &EnvPaths) -> Result<Self> {
        if args.pkgrel == 0 {
            bail!("`--pkgrel` must be >= 1");
        }
        if args.fast && !args.makepkg {
            bail!("`--fast` requires `--makepkg`");
        }
        if let Some(repo_name) = &args.repo_name {
            validate_arch_repo_name(repo_name)?;
        }

        let repo_root = resolve_absolute_path(&resolve_repo_root(args.repo_root.as_deref())?)?;
        let out_dir = resolve_absolute_path(&resolve_out_dir(args, &repo_root, env_paths))?;
        if out_dir == repo_root {
            bail!(
                "`--out-dir` must not be the repository root itself ({})",
                repo_root.display()
            );
        }

        let install_src_path = repo_root
            .join("packaging/arch")
            .join(ARCH_INSTALL_SCRIPTLET);
        if !install_src_path.is_file() {
            bail!(
                "required Arch install scriptlet not found at {}",
                install_src_path.display()
            );
        }

        let pkgver = match &args.pkgver {
            Some(explicit) => {
                validate_arch_pkgver(explicit)?;
                explicit.clone()
            }
            None => derive_arch_pkgver(&repo_root)?,
        };

        let tarball_name = format!("{ARCH_PKGNAME}-{pkgver}.tar.gz");
        let tarball_path = out_dir.join(&tarball_name);
        let pkgbuild_path = out_dir.join("PKGBUILD");
        let srcinfo_path = out_dir.join(".SRCINFO");
        let install_dst_path = out_dir.join(ARCH_INSTALL_SCRIPTLET);
        let makepkg_args = build_makepkg_args(args);
        let cargo_target_dir = resolve_makepkg_cargo_target_dir(args, &repo_root, env_paths)?;
        Ok(Self {
            args,
            pkgver,
            makepkg_args,
            cargo_target_dir,
            repo_root,
            out_dir,
            install_src_path,
            tarball_path,
            pkgbuild_path,
            srcinfo_path,
            install_dst_path,
        })
    }

    pub(super) fn dry_run(&self, out: &mut dyn Write) -> Result<()> {
        let pkgver = &self.pkgver;
        writeln!(
            out,
            "[dry-run] Would stage Arch package `{ARCH_PKGNAME}` version `{pkgver}-{}` in {}",
            self.args.pkgrel,
            self.out_dir.display()
        )?;
        match self.args.source_mode {
            ArchSourceMode::Worktree => writeln!(
                out,
                "[dry-run] Would build deterministic worktree source tarball: {} (from {}, excluding .git/, target/, and output dir)",
                self.tarball_path.display(),
                self.repo_root.display()
            )?,
            ArchSourceMode::GitArchive => writeln!(
                out,
                "[dry-run] Would run: git -C {} archive --format=tar.gz --prefix={ARCH_PKGNAME}-{pkgver}/ -o {} HEAD",
                self.repo_root.display(),
                self.tarball_path.display()
            )?,
        }
        writeln!(
            out,
            "[dry-run] Would compute pure-Rust SHA-256 of {}",
            self.tarball_path.display()
        )?;
        writeln!(
            out,
            "[dry-run] Would write {} (0644)",
            self.pkgbuild_path.display()
        )?;
        writeln!(
            out,
            "[dry-run] Would write {} (0644)",
            self.srcinfo_path.display()
        )?;
        writeln!(
            out,
            "[dry-run] Would stage {} -> {} (0644)",
            self.install_src_path.display(),
            self.install_dst_path.display()
        )?;
        self.describe_tools(out)?;
        writeln!(out, "[dry-run] Dry run complete; no changes were made.")?;
        Ok(())
    }

    fn cargo_profile(&self) -> &'static str {
        if self.args.fast {
            "release-fast"
        } else {
            "release"
        }
    }

    fn describe_tools(&self, out: &mut dyn Write) -> Result<()> {
        let pkgver = &self.pkgver;
        if self.args.makepkg {
            let mut env_prefix = format!("PKGDEST={}", self.out_dir.display());
            if let Some(target_dir) = &self.cargo_target_dir {
                env_prefix.push_str(&format!(" CARGO_TARGET_DIR={}", target_dir.display()));
            }
            env_prefix.push_str(&format!(" KYLVER_CARGO_PROFILE={}", self.cargo_profile()));
            writeln!(
                out,
                "[dry-run] Would run: {env_prefix} makepkg {} (in {})",
                self.makepkg_args.join(" "),
                self.out_dir.display()
            )?;
            writeln!(
                out,
                "[dry-run] Would verify emitted archive matching {ARCH_PKGNAME}-{pkgver}-{}-<arch>.pkg.tar.* via `xtask verify-arch-pkg`",
                self.args.pkgrel
            )?;
        }
        if let Some(repo_name) = &self.args.repo_name {
            let db_path = self.out_dir.join(format!("{repo_name}.db.tar.gz"));
            writeln!(
                out,
                "[dry-run] Would verify packages and run: repo-add {} <built-or-existing .pkg.tar.*>",
                db_path.display()
            )?;
        }
        Ok(())
    }

    pub(super) fn stage(&self, out: &mut dyn Write) -> Result<()> {
        let pkgver = &self.pkgver;
        let install_bytes = fs::read(&self.install_src_path)
            .with_context(|| format!("read {}", self.install_src_path.display()))?;
        fs::create_dir_all(&self.out_dir)
            .with_context(|| format!("create Arch staging directory {}", self.out_dir.display()))?;

        let prefix_dir = format!("{ARCH_PKGNAME}-{pkgver}");
        match self.args.source_mode {
            ArchSourceMode::Worktree => {
                create_worktree_tarball(
                    &self.repo_root,
                    &self.out_dir,
                    &self.tarball_path,
                    &prefix_dir,
                )?;
            }
            ArchSourceMode::GitArchive => {
                create_git_archive_tarball(&self.repo_root, &self.tarball_path, &prefix_dir)?;
            }
        }

        let sha256 = sha256_file(&self.tarball_path)?;
        let base_spec = ArchPackageSpec::for_local_snapshot(
            self.pkgver.clone(),
            self.args.pkgrel,
            sha256.clone(),
        )?;
        let spec = if self.args.fast {
            base_spec.with_fast_options()
        } else {
            base_spec
        };
        let pkgbuild_content = spec.render_pkgbuild();
        let srcinfo_content = spec.render_srcinfo();

        atomic_write_file(
            &self.pkgbuild_path,
            pkgbuild_content.as_bytes(),
            MODE_DATA_FILE,
        )?;
        atomic_write_file(
            &self.srcinfo_path,
            srcinfo_content.as_bytes(),
            MODE_DATA_FILE,
        )?;
        atomic_write_file(&self.install_dst_path, &install_bytes, MODE_DATA_FILE)?;

        writeln!(
            out,
            "Staged Arch package sources for `{ARCH_PKGNAME}` {pkgver}-{} ({}) in {}:",
            self.args.pkgrel,
            self.args.source_mode.as_str(),
            self.out_dir.display()
        )?;
        writeln!(out, "  tarball : {}", self.tarball_path.display())?;
        writeln!(out, "  sha256  : {sha256}")?;
        writeln!(out, "  PKGBUILD: {}", self.pkgbuild_path.display())?;
        writeln!(out, "  .SRCINFO: {}", self.srcinfo_path.display())?;
        writeln!(out, "  install : {}", self.install_dst_path.display())?;
        Ok(())
    }

    fn build(&self, runner: &mut dyn ArchToolRunner, out: &mut dyn Write) -> Result<Vec<PathBuf>> {
        let pkgver = &self.pkgver;
        // Remove any stale matching archives (for example from a prior build with a different
        // `PKGEXT`) so post-build discovery uniquely identifies the freshly built package.
        let stale_pkgs =
            find_built_packages(&self.out_dir, Some((&self.pkgver, self.args.pkgrel)))?;
        for stale in &stale_pkgs {
            writeln!(out, "Removing stale package archive {}", stale.display())?;
            fs::remove_file(stale).with_context(|| {
                format!("remove stale Arch package archive {}", stale.display())
            })?;
        }

        let target_dir_str = self
            .cargo_target_dir
            .as_ref()
            .map(|dir| dir.to_string_lossy().into_owned());
        let makepkg_env = [
            ("CARGO_TARGET_DIR", target_dir_str.as_deref()),
            ("KYLVER_CARGO_PROFILE", Some(self.cargo_profile())),
        ];
        writeln!(
            out,
            "Running `makepkg {}` in {}...",
            self.makepkg_args.join(" "),
            self.out_dir.display()
        )?;
        runner.run_makepkg_with_env(&self.out_dir, &self.makepkg_args, &makepkg_env)?;

        let built_pkgs =
            find_built_packages(&self.out_dir, Some((&self.pkgver, self.args.pkgrel)))?;
        if built_pkgs.is_empty() {
            bail!(
                "`makepkg` succeeded but no built package matching `{ARCH_PKGNAME}-{pkgver}-{}-<arch>.pkg.tar.*` was found in {}",
                self.args.pkgrel,
                self.out_dir.display()
            );
        }
        if built_pkgs.len() != 1 {
            let found: Vec<String> = built_pkgs
                .iter()
                .map(|path| path.display().to_string())
                .collect();
            bail!(
                "`makepkg` produced {} matching packages for `{ARCH_PKGNAME}-{pkgver}-{}` in {} (expected exactly 1): {}",
                built_pkgs.len(),
                self.args.pkgrel,
                self.out_dir.display(),
                found.join(", ")
            );
        }
        Ok(built_pkgs)
    }

    fn existing_packages(&self, repo_name: &str) -> Result<Vec<PathBuf>> {
        let existing_pkgs = find_built_packages(&self.out_dir, None)?;
        if existing_pkgs.is_empty() {
            bail!(
                "`--repo-name {repo_name}` requested without `--makepkg`, but no built `{ARCH_PKGNAME}-<pkgver>-<pkgrel>-<arch>.pkg.tar.*` archive exists in {} (run with `--makepkg` or build the package first)",
                self.out_dir.display()
            );
        }
        Ok(existing_pkgs)
    }

    pub(super) fn run_tools(
        &self,
        runner: &mut dyn ArchToolRunner,
        out: &mut dyn Write,
    ) -> Result<()> {
        let packages = if self.args.makepkg {
            self.build(runner, out)?
        } else if let Some(repo_name) = &self.args.repo_name {
            self.existing_packages(repo_name)?
        } else {
            return Ok(());
        };
        for pkg in &packages {
            run_verify_arch_pkg(
                &VerifyArchPkgArgs {
                    package: pkg.clone(),
                    repo_root: Some(self.repo_root.clone()),
                },
                out,
            )?;
        }

        if let Some(repo_name) = &self.args.repo_name {
            let db_path = self.out_dir.join(format!("{repo_name}.db.tar.gz"));
            let qualifier = if self.args.makepkg {
                ""
            } else {
                "verified existing "
            };
            writeln!(
                out,
                "Updating local pacman repository {} with {} {qualifier}package(s)...",
                db_path.display(),
                packages.len()
            )?;
            runner.run_repo_add(&db_path, &packages)?;
        }
        Ok(())
    }
}

fn resolve_out_dir(args: &PkgArchArgs, repo_root: &Path, env_paths: &EnvPaths) -> PathBuf {
    if let Some(dir) = &args.out_dir {
        return dir.clone();
    }
    let target_root = env_paths
        .cargo_target_dir
        .clone()
        .unwrap_or_else(|| repo_root.join("target"));
    target_root.join("arch-pkg")
}

fn resolve_makepkg_cargo_target_dir(
    args: &PkgArchArgs,
    repo_root: &Path,
    env_paths: &EnvPaths,
) -> Result<Option<PathBuf>> {
    if args.cleanbuild {
        return Ok(None);
    }
    if let Some(dir) = &env_paths.cargo_target_dir {
        return resolve_absolute_path(dir).map(Some);
    }
    Ok(Some(repo_root.join("target/arch-pkg-cargo")))
}

fn build_makepkg_args(args: &PkgArchArgs) -> Vec<&'static str> {
    let mut cmd_args = vec!["--force", "--noconfirm"];
    if args.syncdeps {
        cmd_args.push("--syncdeps");
    }
    if args.nocheck || args.fast {
        cmd_args.push("--nocheck");
    }
    if args.cleanbuild {
        cmd_args.push("--cleanbuild");
    }
    cmd_args
}
