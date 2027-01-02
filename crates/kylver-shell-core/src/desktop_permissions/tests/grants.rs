// SPDX-License-Identifier: MIT

use std::fs;
use std::path::Path;

use kylver_luau::ManifestSource;

use crate::desktop_permissions::{
    GRANTS_FILE_NAME, GrantBinding, GrantDecision, GrantKey, GrantStore, MAX_GRANTS_FILE_BYTES,
    resolve_grants_store_path,
};

fn sample_binding(origin: ManifestSource, digest: &str, fp: &str) -> GrantBinding {
    GrantBinding {
        origin,
        package_digest: digest.to_owned(),
        normalized_rule_fingerprint: fp.to_owned(),
    }
}

#[test]
fn xdg_path_prefers_state_home_and_falls_back_to_config_home() {
    let state = Path::new("/tmp/state");
    let config = Path::new("/tmp/config");
    assert_eq!(
        resolve_grants_store_path(Some(state), Some(config)),
        Some(state.join("kylver").join(GRANTS_FILE_NAME))
    );
    assert_eq!(
        resolve_grants_store_path(None, Some(config)),
        Some(config.join("kylver").join(GRANTS_FILE_NAME))
    );
    assert_eq!(resolve_grants_store_path(None, None), None);
}

#[test]
fn grant_store_round_trips_atomically_with_private_mode() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("state/desktop-widget-grants.toml");

    let mut store = GrantStore::new();
    let binding = sample_binding(ManifestSource::User, "pkg-aaa", "rule-111");
    let rev1 = store
        .set_decision(
            GrantKey {
                placement_id: "clock-1",
                rule_id: "uptime",
            },
            binding.clone(),
            GrantDecision::Granted,
        )
        .expect("grant");
    assert!(rev1 >= 1);
    store.save_atomic(&path).expect("save");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    let loaded = GrantStore::load_from_path(&path).expect("load");
    assert_eq!(
        loaded.effective_decision("clock-1", "uptime", &binding),
        (GrantDecision::Granted, rev1)
    );
    assert_eq!(loaded.duplicate_placement_grants("clock-1", "clock-2"), 0);
    assert_eq!(loaded.import_settings_grants("clock-2"), 0);
    assert_eq!(
        loaded.effective_decision("clock-2", "uptime", &binding).0,
        GrantDecision::Pending
    );
}

#[test]
fn grant_invalidates_on_origin_digest_or_rule_change_and_revoke_bumps_revision() {
    let mut store = GrantStore::new();
    let orig = sample_binding(ManifestSource::Bundled, "digest-1", "fp-1");
    let rev = store
        .set_decision(
            GrantKey {
                placement_id: "desk-1",
                rule_id: "play",
            },
            orig.clone(),
            GrantDecision::Granted,
        )
        .expect("grant");

    assert_eq!(
        store.effective_decision("desk-1", "play", &orig),
        (GrantDecision::Granted, rev)
    );
    let diff_origin = sample_binding(ManifestSource::User, "digest-1", "fp-1");
    assert_eq!(
        store.effective_decision("desk-1", "play", &diff_origin).0,
        GrantDecision::Pending
    );
    let diff_digest = sample_binding(ManifestSource::Bundled, "digest-2", "fp-1");
    assert_eq!(
        store.effective_decision("desk-1", "play", &diff_digest).0,
        GrantDecision::Pending
    );
    let diff_rule = sample_binding(ManifestSource::Bundled, "digest-1", "fp-2");
    assert_eq!(
        store.effective_decision("desk-1", "play", &diff_rule).0,
        GrantDecision::Pending
    );

    assert!(store.reconcile_binding("desk-1", "play", &diff_origin));
    assert_eq!(
        store.effective_decision("desk-1", "play", &orig).0,
        GrantDecision::Pending
    );

    let revoked_rev = store.revoke_rule("desk-1", "play");
    assert!(revoked_rev > rev);
    assert_eq!(
        store.effective_decision("desk-1", "play", &diff_origin),
        (GrantDecision::Denied, revoked_rev)
    );
}

#[test]
fn corrupt_grant_file_fails_closed() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("grants.toml");
    fs::write(&path, "not = [valid toml").expect("write");
    assert!(GrantStore::load_from_path(&path).is_err());

    fs::write(&path, "version = 99\nnext_revision = 1\ngrants = []\n").expect("write");
    assert!(GrantStore::load_from_path(&path).is_err());

    let dup = "\
version = 1
next_revision = 3
[[grants]]
placement_id = \"p1\"
rule_id = \"r1\"
origin = \"user\"
package_digest = \"d1\"
normalized_rule_fingerprint = \"f1\"
grant_revision = 1
decision = \"granted\"
[[grants]]
placement_id = \"p1\"
rule_id = \"r1\"
origin = \"user\"
package_digest = \"d1\"
normalized_rule_fingerprint = \"f1\"
grant_revision = 2
decision = \"denied\"
";
    fs::write(&path, dup).expect("write dup");
    assert!(GrantStore::load_from_path(&path).is_err());
}

#[test]
fn rejects_symlinks_oversized_files_and_empty_bindings() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let target = tmp.path().join("real.toml");
    fs::write(&target, "version = 1\nnext_revision = 1\ngrants = []\n").expect("write");
    let link = tmp.path().join("link.toml");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        assert!(GrantStore::load_from_path(&link).is_err());
    }

    let huge = tmp.path().join("huge.toml");
    let f = fs::File::create(&huge).expect("create");
    f.set_len(MAX_GRANTS_FILE_BYTES + 1).expect("set_len");
    assert!(GrantStore::load_from_path(&huge).is_err());

    let mut store = GrantStore::new();
    let key = GrantKey {
        placement_id: "p1",
        rule_id: "r1",
    };
    assert!(
        store
            .set_decision(
                key,
                sample_binding(ManifestSource::User, "  ", "fp"),
                GrantDecision::Granted
            )
            .is_err()
    );
    assert!(
        store
            .set_decision(
                key,
                sample_binding(ManifestSource::User, "digest", ""),
                GrantDecision::Granted
            )
            .is_err()
    );
}
