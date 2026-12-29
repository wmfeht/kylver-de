// SPDX-License-Identifier: MIT

use std::fs;
use std::path::{Path, PathBuf};

use clap::Parser;
use tempfile::TempDir;
use xtask::{Cli, EnvPaths, PkgArchArgs, run_pkg_arch_with_runner};

use super::{RecordingArchRunner, git_available, has_git_checkout, repo_args, repo_root};

fn run_mocked_makepkg(
    out_dir: &Path,
    args: PkgArchArgs,
    env_paths: &EnvPaths,
) -> RecordingArchRunner {
    let mut runner = RecordingArchRunner {
        emit_pkg_spec: Some((args.pkgver.clone().expect("pkgver"), args.pkgrel, true)),
        ..RecordingArchRunner::default()
    };
    run_pkg_arch_with_runner(&args, env_paths, &mut runner, &mut Vec::new())
        .expect("mocked makepkg run");
    assert!(out_dir.is_dir(), "expected staged out_dir");
    runner
}

fn expected_makepkg_env(target: Option<String>, profile: &str) -> Vec<(String, Option<String>)> {
    vec![
        ("CARGO_TARGET_DIR".to_owned(), target),
        ("KYLVER_CARGO_PROFILE".to_owned(), Some(profile.to_owned())),
    ]
}

#[test]
fn pkg_arch_makepkg_defaults_to_persistent_target_dir_and_honors_cleanbuild_and_env() {
    let root = repo_root();
    if !has_git_checkout(&root) || !git_available() {
        return;
    }

    let temp = TempDir::new().expect("tempdir");
    let pkgver = "0.1.0.r88.g1234567";
    let pkgrel = 1;

    let default_dir = temp.path().join("arch-default");
    let default_runner = run_mocked_makepkg(
        &default_dir,
        PkgArchArgs {
            stage_only: false,
            makepkg: true,
            ..repo_args(root.clone(), &default_dir, pkgver, pkgrel)
        },
        &EnvPaths::default(),
    );
    let expected_default = root
        .join("target/arch-pkg-cargo")
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        default_runner.makepkg_envs[0],
        expected_makepkg_env(Some(expected_default), "release")
    );

    let custom_target = temp.path().join("custom-cargo-target");
    let env_paths = EnvPaths {
        cargo_target_dir: Some(custom_target.clone()),
        ..EnvPaths::default()
    };
    let env_dir = temp.path().join("arch-env");
    let env_runner = run_mocked_makepkg(
        &env_dir,
        PkgArchArgs {
            stage_only: false,
            makepkg: true,
            ..repo_args(root.clone(), &env_dir, pkgver, pkgrel)
        },
        &env_paths,
    );
    assert_eq!(
        env_runner.makepkg_envs[0],
        expected_makepkg_env(
            Some(custom_target.to_string_lossy().into_owned()),
            "release"
        )
    );

    let clean_dir = temp.path().join("arch-clean");
    let clean_runner = run_mocked_makepkg(
        &clean_dir,
        PkgArchArgs {
            stage_only: false,
            makepkg: true,
            cleanbuild: true,
            ..repo_args(root, &clean_dir, pkgver, pkgrel)
        },
        &env_paths,
    );
    assert_eq!(
        clean_runner.makepkg_envs[0],
        expected_makepkg_env(None, "release")
    );
}

#[test]
fn pkg_arch_makepkg_resolves_relative_cargo_target_dir_against_caller_cwd() {
    let root = repo_root();
    if !has_git_checkout(&root) || !git_available() {
        return;
    }

    let temp = TempDir::new().expect("tempdir");
    let out_dir = temp.path().join("arch-rel");
    let rel_target = PathBuf::from("relative-arch-target");
    let expected_abs = std::env::current_dir()
        .expect("cwd")
        .join(&rel_target)
        .to_string_lossy()
        .into_owned();
    let env_paths = EnvPaths {
        cargo_target_dir: Some(rel_target),
        ..EnvPaths::default()
    };

    let runner = run_mocked_makepkg(
        &out_dir,
        PkgArchArgs {
            stage_only: false,
            makepkg: true,
            ..repo_args(root, &out_dir, "0.1.0.r89.g1234568", 1)
        },
        &env_paths,
    );
    assert_eq!(
        runner.makepkg_envs[0],
        expected_makepkg_env(Some(expected_abs), "release")
    );
}

#[test]
fn pkg_arch_fast_requires_makepkg_and_sets_nocheck_profile_and_no_debug() {
    assert!(
        Cli::try_parse_from(["xtask", "pkg-arch", "--stage-only", "--fast"]).is_err(),
        "--stage-only --fast must fail"
    );

    let root = repo_root();
    if !has_git_checkout(&root) || !git_available() {
        return;
    }

    let temp = TempDir::new().expect("tempdir");
    let rejected_dir = temp.path().join("arch-fast-rejected");
    let err = run_pkg_arch_with_runner(
        &PkgArchArgs {
            fast: true,
            ..repo_args(root.clone(), &rejected_dir, "0.1.0.r99.gabcdef0", 1)
        },
        &EnvPaths::default(),
        &mut RecordingArchRunner::default(),
        &mut Vec::new(),
    )
    .expect_err("--fast without --makepkg must fail");
    assert!(err.to_string().contains("--fast"));
    assert!(!rejected_dir.exists());

    let out_dir = temp.path().join("arch-fast");
    let runner = run_mocked_makepkg(
        &out_dir,
        PkgArchArgs {
            stage_only: false,
            makepkg: true,
            fast: true,
            ..repo_args(root.clone(), &out_dir, "0.1.0.r99.gabcdef0", 1)
        },
        &EnvPaths::default(),
    );

    assert!(
        runner.makepkg_calls[0]
            .1
            .iter()
            .any(|arg| arg == "--nocheck")
    );
    assert!(runner.makepkg_envs[0].contains(&(
        "KYLVER_CARGO_PROFILE".to_owned(),
        Some("release-fast".to_owned()),
    )));
    let staged_pkgbuild = fs::read_to_string(out_dir.join("PKGBUILD")).expect("read PKGBUILD");
    assert!(staged_pkgbuild.contains("options=('!lto' '!debug')"));
    let staged_srcinfo = fs::read_to_string(out_dir.join(".SRCINFO")).expect("read .SRCINFO");
    assert!(staged_srcinfo.contains("\toptions = !debug\n"));
    let canonical_pkgbuild =
        fs::read_to_string(root.join("packaging/arch/PKGBUILD")).expect("read canonical PKGBUILD");
    assert!(canonical_pkgbuild.contains("options=('!lto')"));
    assert!(!canonical_pkgbuild.contains("!debug"));
}
