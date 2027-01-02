// SPDX-License-Identifier: MIT

use std::fs;
use std::path::Path;

use kylver_luau::ManifestSource;

use crate::desktop_permissions::{
    GRANTS_FILE_NAME, GrantBinding, GrantDecision, GrantKey, GrantStore, resolve_grants_store_path,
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
}
