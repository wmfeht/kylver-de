// SPDX-License-Identifier: MIT

use std::fs;
use std::path::Path;

use tempfile::TempDir;
use xtask::{EnvPaths, PkgArchArgs, run_pkg_arch_with_runner};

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
        vec![("CARGO_TARGET_DIR".to_owned(), Some(expected_default))]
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
        vec![(
            "CARGO_TARGET_DIR".to_owned(),
            Some(custom_target.to_string_lossy().into_owned()),
        )]
    );

    let clean_dir = temp.path().join("arch-clean");
    let clean_runner = run_mocked_makepkg(
        &clean_dir,
        PkgArchArgs {
            stage_only: false,
            makepkg: true,
            cleanbuild: true,
            ..repo_args(root.clone(), &clean_dir, pkgver, pkgrel)
        },
        &env_paths,
    );
    assert_eq!(
        clean_runner.makepkg_envs[0],
        vec![("CARGO_TARGET_DIR".to_owned(), None)]
    );
}

#[test]
fn pkg_arch_fast_sets_nocheck_release_fast_profile_and_no_debug_options() {
    let root = repo_root();
    if !has_git_checkout(&root) || !git_available() {
        return;
    }

    let temp = TempDir::new().expect("tempdir");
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
            .any(|arg| arg == "--nocheck"),
        "expected --nocheck in {:?}",
        runner.makepkg_calls[0].1
    );
    assert!(runner.makepkg_envs[0].contains(&(
        "KYLVER_CARGO_PROFILE".to_owned(),
        Some("release-fast".to_owned()),
    )));
    let staged_pkgbuild = fs::read_to_string(out_dir.join("PKGBUILD")).expect("read PKGBUILD");
    assert!(
        staged_pkgbuild.contains("options=('!lto' '!debug')"),
        "unexpected options in staged PKGBUILD:\n{staged_pkgbuild}"
    );
    let staged_srcinfo = fs::read_to_string(out_dir.join(".SRCINFO")).expect("read .SRCINFO");
    assert!(staged_srcinfo.contains("\toptions = !debug\n"));

    let canonical_pkgbuild =
        fs::read_to_string(root.join("packaging/arch/PKGBUILD")).expect("read canonical PKGBUILD");
    assert!(canonical_pkgbuild.contains("options=('!lto')"));
    assert!(!canonical_pkgbuild.contains("!debug"));
}
