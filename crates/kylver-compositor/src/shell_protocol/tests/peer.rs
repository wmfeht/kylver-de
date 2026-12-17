// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn verify_peer_identity_accepts_matching_uid_and_canonical_or_symlink_exe() {
    let dir = TempDir::new().expect("create tempdir");
    let shell_bin = dir.path().join("kylver-shell");
    fs::write(&shell_bin, b"#!/bin/sh\n").expect("write dummy shell binary");
    let shell_canon = fs::canonicalize(&shell_bin).expect("canonicalize shell binary");

    let uid = Uid::from_raw(1000);
    assert_eq!(
        verify_peer_identity(4242, uid, uid, &shell_bin, &shell_canon),
        TrustDecision::TrustedShell {
            pid: 4242,
            exe: shell_canon.clone(),
        }
    );

    // Symlink resolving to the canonical binary must also be accepted (e.g. /bin -> /usr/bin).
    let alias = dir.path().join("kylver-shell-link");
    symlink(&shell_bin, &alias).expect("create symlink to shell binary");
    assert_eq!(
        verify_peer_identity(4243, uid, uid, &alias, &shell_canon),
        TrustDecision::TrustedShell {
            pid: 4243,
            exe: shell_canon,
        }
    );
}

#[test]
fn verify_peer_identity_rejects_uid_exe_symlink_dangling_and_deleted_mismatches() {
    let dir = TempDir::new().expect("create tempdir");
    let shell_bin = dir.path().join("kylver-shell");
    let other_bin = dir.path().join("other-client");
    fs::write(&shell_bin, b"shell").expect("write shell binary");
    fs::write(&other_bin, b"other").expect("write other binary");
    let shell_canon = fs::canonicalize(&shell_bin).expect("canonicalize shell");
    let other_canon = fs::canonicalize(&other_bin).expect("canonicalize other");

    let expected_uid = Uid::from_raw(1000);
    let wrong_uid = Uid::from_raw(1001);

    // 1. Wrong UID rejected.
    assert_eq!(
        verify_peer_identity(100, wrong_uid, expected_uid, &shell_bin, &shell_canon),
        TrustDecision::Untrusted {
            reason: TrustRejectionReason::UidMismatch {
                actual: 1001,
                expected: 1000,
            },
        }
    );

    // 2. Wrong executable rejected.
    assert_eq!(
        verify_peer_identity(101, expected_uid, expected_uid, &other_bin, &shell_canon),
        TrustDecision::Untrusted {
            reason: TrustRejectionReason::ExecutableMismatch {
                actual: other_canon.clone(),
                expected: shell_canon.clone(),
            },
        }
    );

    // 3. Symlink pointing to wrong executable rejected.
    let fake_link = dir.path().join("spoofed-kylver-shell");
    symlink(&other_bin, &fake_link).expect("create spoofed symlink");
    assert_eq!(
        verify_peer_identity(102, expected_uid, expected_uid, &fake_link, &shell_canon),
        TrustDecision::Untrusted {
            reason: TrustRejectionReason::ExecutableMismatch {
                actual: other_canon,
                expected: shell_canon.clone(),
            },
        }
    );

    // 4. Dangling symlink rejected.
    let dangling = dir.path().join("dangling-shell");
    symlink(dir.path().join("missing-target"), &dangling).expect("create dangling symlink");
    assert_eq!(
        verify_peer_identity(103, expected_uid, expected_uid, &dangling, &shell_canon),
        TrustDecision::Untrusted {
            reason: TrustRejectionReason::CanonicalizationFailed { path: dangling },
        }
    );

    check_deleted_executables(&dir, &shell_canon, expected_uid);
}

fn check_deleted_executables(dir: &TempDir, shell_canon: &Path, expected_uid: Uid) {
    // 5. Kernel ` (deleted)` proc exe link rejected (even if a file with that literal suffix
    //    were somehow present on disk).
    let deleted_synthetic = PathBuf::from(format!("{} (deleted)", shell_canon.display()));
    assert_eq!(
        verify_peer_identity(
            104,
            expected_uid,
            expected_uid,
            &deleted_synthetic,
            shell_canon
        ),
        TrustDecision::Untrusted {
            reason: TrustRejectionReason::DeletedExecutable {
                exe: deleted_synthetic,
            },
        }
    );

    let literal_deleted = dir.path().join("kylver-shell (deleted)");
    fs::write(&literal_deleted, b"deleted-suffix").expect("write literal deleted file");
    assert_eq!(
        verify_peer_identity(
            105,
            expected_uid,
            expected_uid,
            &literal_deleted,
            shell_canon
        ),
        TrustDecision::Untrusted {
            reason: TrustRejectionReason::DeletedExecutable {
                exe: literal_deleted,
            },
        }
    );
}

#[test]
fn cgroup_mentions_unit_matches_exact_systemd_unit_segment() {
    let valid_v2 =
        "0::/user.slice/user-1000.slice/user@1000.service/app.slice/kylver-shell.service\n";
    assert!(cgroup_mentions_unit(valid_v2, "kylver-shell.service"));

    let valid_subgroup =
        "0::/user.slice/user-1000.slice/user@1000.service/kylver-shell.service/worker\n";
    assert!(cgroup_mentions_unit(valid_subgroup, "kylver-shell.service"));

    let spoofed_prefix =
        "0::/user.slice/user-1000.slice/user@1000.service/fake-kylver-shell.service\n";
    assert!(!cgroup_mentions_unit(
        spoofed_prefix,
        "kylver-shell.service"
    ));

    let other_unit = "0::/user.slice/user-1000.slice/user@1000.service/foot.service\n";
    assert!(!cgroup_mentions_unit(other_unit, "kylver-shell.service"));
}

#[test]
fn classify_accepted_client_enforces_ownership_mode_and_peercred() {
    let current_exe = std::env::current_exe().expect("resolve current test executable");
    let current_uid = getuid();
    let current_pid = i32::try_from(std::process::id()).expect("current pid fits i32");

    let matching_trust = ExternalShellTrustConfig {
        expected_uid: current_uid,
        expected_exe: current_exe.clone(),
        require_systemd_unit: None,
    };

    let (server_sock, _client_sock) = UnixStream::pair().expect("create UnixStream pair");

    // CompositorOwned and Disabled must NEVER trust connections accepted on WAYLAND_DISPLAY.
    assert!(
        !classify_accepted_client(
            &server_sock,
            ShellOwnershipMode::CompositorOwned,
            Some(&matching_trust),
        )
        .is_trusted_shell
    );
    assert!(
        !classify_accepted_client(
            &server_sock,
            ShellOwnershipMode::Disabled,
            Some(&matching_trust),
        )
        .is_trusted_shell
    );

    // ExternalSystemd without trust config stays untrusted.
    assert!(
        !classify_accepted_client(&server_sock, ShellOwnershipMode::ExternalSystemd, None)
            .is_trusted_shell
    );

    // ExternalSystemd with matching UID + canonical exe authenticates peer via SO_PEERCRED.
    let trusted = classify_accepted_client(
        &server_sock,
        ShellOwnershipMode::ExternalSystemd,
        Some(&matching_trust),
    );
    assert!(trusted.is_trusted_shell);
    assert_eq!(trusted.trusted_shell_pid, Some(current_pid));

    // ExternalSystemd rejects mismatched UID.
    let wrong_uid = Uid::from_raw(current_uid.as_raw().wrapping_add(1));
    let bad_uid_trust = ExternalShellTrustConfig {
        expected_uid: wrong_uid,
        expected_exe: current_exe,
        require_systemd_unit: None,
    };
    assert!(
        !classify_accepted_client(
            &server_sock,
            ShellOwnershipMode::ExternalSystemd,
            Some(&bad_uid_trust),
        )
        .is_trusted_shell
    );

    // ExternalSystemd rejects mismatched executable.
    let dir = TempDir::new().expect("create tempdir");
    let different_exe = dir.path().join("not-this-test-binary");
    fs::write(&different_exe, b"other").expect("write other file");
    let bad_exe_trust = ExternalShellTrustConfig {
        expected_uid: current_uid,
        expected_exe: different_exe,
        require_systemd_unit: None,
    };
    assert!(
        !classify_accepted_client(
            &server_sock,
            ShellOwnershipMode::ExternalSystemd,
            Some(&bad_exe_trust),
        )
        .is_trusted_shell
    );
}
