// SPDX-License-Identifier: MIT

use std::fs;
use std::os::unix::fs::PermissionsExt;

use kylver_luau::ManifestSource;
use kylver_shell_core::desktop_permissions::{
    GrantBinding, GrantDecision, GrantKey, GrantStore, MAX_GRANTS_FILE_BYTES,
};

use super::{
    CheckResult, DIGESTS, DesktopPermissionsAction, DesktopPermissionsApp, FINGERPRINTS,
    PLACEMENTS, RULES, ShadowGrant, ensure, fail, pick,
};

fn make_binding(user_origin: bool, digest: u8, fp: u8) -> GrantBinding {
    GrantBinding {
        origin: if user_origin {
            ManifestSource::User
        } else {
            ManifestSource::Bundled
        },
        package_digest: pick(DIGESTS, digest).to_owned(),
        normalized_rule_fingerprint: pick(FINGERPRINTS, fp).to_owned(),
    }
}

fn decision_from_u8(v: u8) -> GrantDecision {
    match v % 3 {
        0 => GrantDecision::Granted,
        1 => GrantDecision::Denied,
        _ => GrantDecision::Pending,
    }
}

fn record_rev(app: &mut DesktopPermissionsApp, rev: u64, label: &str) -> CheckResult {
    ensure(
        rev > app.last_grant_rev,
        "grant-rev-monotonic",
        format!("{label}: rev {rev} <= {}", app.last_grant_rev),
    )?;
    app.last_grant_rev = rev;
    Ok(())
}

fn invalidate_tickets(app: &mut DesktopPermissionsApp, pid: &str, rule_filter: Option<&str>) {
    for tracked in &mut app.tickets {
        let same_pid = tracked.ticket.placement_id == pid;
        let same_rule = rule_filter.is_none_or(|r| tracked.ticket.rule_id == r);
        if same_pid && same_rule {
            tracked.expected_live = false;
        }
    }
}

pub(crate) fn apply(
    app: &mut DesktopPermissionsApp,
    action: DesktopPermissionsAction,
) -> CheckResult {
    use DesktopPermissionsAction::*;
    match action {
        GrantSet {
            placement,
            rule,
            user_origin,
            digest,
            fp,
            decision,
        } => {
            let key = GrantKey {
                placement_id: pick(PLACEMENTS, placement),
                rule_id: pick(RULES, rule),
            };
            let binding = make_binding(user_origin, digest, fp);
            set_grant(app, key, binding, decision_from_u8(decision))
        }
        GrantCheckBinding {
            placement,
            rule,
            user_origin,
            digest,
            fp,
        } => check_binding(
            app,
            pick(PLACEMENTS, placement),
            pick(RULES, rule),
            make_binding(user_origin, digest, fp),
        ),
        GrantReconcile {
            placement,
            rule,
            user_origin,
            digest,
            fp,
        } => reconcile_grant(
            app,
            pick(PLACEMENTS, placement),
            pick(RULES, rule),
            make_binding(user_origin, digest, fp),
        ),
        GrantRevokeRule { placement, rule } => {
            revoke_rule(app, pick(PLACEMENTS, placement), pick(RULES, rule))
        }
        GrantRevokePlacement { placement } => revoke_placement(app, pick(PLACEMENTS, placement)),
        GrantRemovePlacement { placement } => {
            remove_placement(app, pick(PLACEMENTS, placement));
            Ok(())
        }
        GrantZeroConferral { src, dst } => check_zero_conferral(app, src, dst),
        GrantRoundTrip => check_round_trip(app),
        GrantNegativeFiles => check_negative_files(),
        GrantRuleIndependence => check_rule_independence(),
        _ => fail("grant-unknown-action", "unexpected action in grants"),
    }
}

fn set_grant(
    app: &mut DesktopPermissionsApp,
    key: GrantKey<'_>,
    binding: GrantBinding,
    dec: GrantDecision,
) -> CheckResult {
    let rev = app
        .grants
        .set_decision(key, binding.clone(), dec)
        .map_err(|e| ("grant-set-ok".to_owned(), format!("{e}")))?;
    record_rev(app, rev, "set_decision")?;
    let entry = ShadowGrant {
        binding,
        decision: dec,
        rev,
    };
    app.shadow_grants
        .insert((key.placement_id.to_owned(), key.rule_id.to_owned()), entry);
    invalidate_tickets(app, key.placement_id, Some(key.rule_id));
    Ok(())
}

fn check_binding(
    app: &DesktopPermissionsApp,
    pid: &str,
    rid: &str,
    query: GrantBinding,
) -> CheckResult {
    let got = app.grants.effective_decision(pid, rid, &query);
    let expected = match app.shadow_grants.get(&(pid.to_owned(), rid.to_owned())) {
        None => (GrantDecision::Pending, 0),
        Some(entry) if entry.binding == query => (entry.decision, entry.rev),
        Some(entry) => (GrantDecision::Pending, entry.rev),
    };
    ensure(
        got == expected,
        "grant-binding-match",
        format!("got {got:?}, expected {expected:?} for ({pid}, {rid})"),
    )
}

fn reconcile_grant(
    app: &mut DesktopPermissionsApp,
    pid: &str,
    rid: &str,
    binding: GrantBinding,
) -> CheckResult {
    let changed = app.grants.reconcile_binding(pid, rid, &binding);
    let key = (pid.to_owned(), rid.to_owned());
    let Some(existing) = app.shadow_grants.get(&key).cloned() else {
        return ensure(!changed, "grant-reconcile-missing", "missing entry changed");
    };
    if existing.binding == binding {
        return ensure(
            !changed,
            "grant-reconcile-same",
            "identical binding changed",
        );
    }
    ensure(changed, "grant-reconcile-diff", "changed binding ignored")?;
    let (_, new_rev) = app.grants.effective_decision(pid, rid, &binding);
    record_rev(app, new_rev, "reconcile_binding")?;
    let updated = ShadowGrant {
        binding,
        decision: GrantDecision::Pending,
        rev: new_rev,
    };
    app.shadow_grants.insert(key, updated);
    invalidate_tickets(app, pid, Some(rid));
    Ok(())
}

fn revoke_rule(app: &mut DesktopPermissionsApp, pid: &str, rid: &str) -> CheckResult {
    let rev = app.grants.revoke_rule(pid, rid);
    record_rev(app, rev, "revoke_rule")?;
    if let Some(entry) = app.shadow_grants.get_mut(&(pid.to_owned(), rid.to_owned())) {
        entry.decision = GrantDecision::Denied;
        entry.rev = rev;
    }
    invalidate_tickets(app, pid, Some(rid));
    Ok(())
}

fn revoke_placement(app: &mut DesktopPermissionsApp, pid: &str) -> CheckResult {
    let rev = app.grants.revoke_placement(pid);
    record_rev(app, rev, "revoke_placement")?;
    for ((p, _), entry) in &mut app.shadow_grants {
        if p == pid {
            entry.decision = GrantDecision::Denied;
            entry.rev = rev;
        }
    }
    invalidate_tickets(app, pid, None);
    Ok(())
}

fn remove_placement(app: &mut DesktopPermissionsApp, pid: &str) {
    app.grants.remove_placement(pid);
    app.shadow_grants.retain(|(p, _), _| p != pid);
    invalidate_tickets(app, pid, None);
}

fn check_zero_conferral(app: &DesktopPermissionsApp, src: u8, dst: u8) -> CheckResult {
    let src_id = pick(PLACEMENTS, src);
    let dst_id = format!("{}-copy", pick(PLACEMENTS, dst));
    let conferred = app.grants.duplicate_placement_grants(src_id, &dst_id)
        + app.grants.import_settings_grants(&dst_id);
    ensure(
        conferred == 0,
        "grant-zero-conferral",
        "duplicate or import conferred grants",
    )?;
    let probe = make_binding(true, 0, 0);
    for rule in RULES {
        let (dec, rev) = app.grants.effective_decision(&dst_id, rule, &probe);
        ensure(
            (dec, rev) == (GrantDecision::Pending, 0),
            "grant-zero-conferral-effective",
            format!("copy {dst_id} rule {rule} got ({dec:?}, {rev})"),
        )?;
    }
    Ok(())
}

pub(crate) fn check_shadow(app: &DesktopPermissionsApp) -> CheckResult {
    ensure(
        app.grants.len() == app.shadow_grants.len(),
        "grant-shadow-len",
        format!(
            "grants len {} != shadow {}",
            app.grants.len(),
            app.shadow_grants.len()
        ),
    )?;
    for ((pid, rid), expected) in &app.shadow_grants {
        let got = app.grants.effective_decision(pid, rid, &expected.binding);
        ensure(
            got == (expected.decision, expected.rev),
            "grant-shadow-match",
            format!(
                "({pid}, {rid}) got {got:?}, expected ({:?}, {})",
                expected.decision, expected.rev
            ),
        )?;
        check_origin_invalidates(&app.grants, pid, rid, &expected.binding)?;
    }
    Ok(())
}

fn check_origin_invalidates(
    grants: &GrantStore,
    pid: &str,
    rid: &str,
    binding: &GrantBinding,
) -> CheckResult {
    let alt = GrantBinding {
        origin: match binding.origin {
            ManifestSource::Bundled => ManifestSource::User,
            ManifestSource::User => ManifestSource::Bundled,
        },
        ..binding.clone()
    };
    ensure(
        grants.effective_decision(pid, rid, &alt).0 == GrantDecision::Pending,
        "grant-origin-invalidates",
        format!("({pid}, {rid}) survived origin change"),
    )
}

fn check_round_trip(app: &DesktopPermissionsApp) -> CheckResult {
    let tmp = tempfile::tempdir().map_err(|e| ("grant-tmp".to_owned(), format!("{e}")))?;
    let path = tmp.path().join("state/desktop-widget-grants.toml");
    app.grants
        .save_atomic(&path)
        .map_err(|e| ("grant-save".to_owned(), format!("{e}")))?;
    let mode = fs::metadata(&path)
        .map_err(|e| ("grant-meta".to_owned(), format!("{e}")))?
        .permissions()
        .mode()
        & 0o777;
    ensure(
        mode == 0o600,
        "grant-private-mode",
        format!("mode={mode:o}"),
    )?;
    let loaded =
        GrantStore::load_from_path(&path).map_err(|e| ("grant-load".to_owned(), format!("{e}")))?;
    ensure(
        loaded.len() == app.shadow_grants.len(),
        "grant-roundtrip-len",
        "reloaded store length mismatch",
    )?;
    for ((pid, rid), expected) in &app.shadow_grants {
        let got = loaded.effective_decision(pid, rid, &expected.binding);
        ensure(
            got == (expected.decision, expected.rev),
            "grant-roundtrip-entry",
            format!("roundtrip mismatch for ({pid}, {rid})"),
        )?;
    }
    Ok(())
}

fn check_negative_files() -> CheckResult {
    let tmp = tempfile::tempdir().map_err(|e| ("grant-neg-tmp".to_owned(), format!("{e}")))?;
    check_duplicate_rejected(tmp.path())?;
    check_symlink_and_oversize_rejected(tmp.path())?;
    check_empty_bindings_rejected()
}

fn check_duplicate_rejected(dir: &std::path::Path) -> CheckResult {
    let dup_path = dir.join("dup.toml");
    let dup = "version = 1\nnext_revision = 3\n\
        [[grants]]\nplacement_id = \"p1\"\nrule_id = \"r1\"\norigin = \"user\"\n\
        package_digest = \"d1\"\nnormalized_rule_fingerprint = \"f1\"\ngrant_revision = 1\ndecision = \"granted\"\n\
        [[grants]]\nplacement_id = \"p1\"\nrule_id = \"r1\"\norigin = \"user\"\n\
        package_digest = \"d1\"\nnormalized_rule_fingerprint = \"f1\"\ngrant_revision = 2\ndecision = \"denied\"\n";
    fs::write(&dup_path, dup).map_err(|e| ("grant-dup-write".to_owned(), format!("{e}")))?;
    ensure(
        GrantStore::load_from_path(&dup_path).is_err(),
        "grant-reject-dup",
        "duplicate (placement_id, rule_id) accepted",
    )
}

fn check_symlink_and_oversize_rejected(dir: &std::path::Path) -> CheckResult {
    let real = dir.join("real.toml");
    fs::write(&real, "version = 1\nnext_revision = 1\ngrants = []\n")
        .map_err(|e| ("grant-real-write".to_owned(), format!("{e}")))?;
    let link = dir.join("link.toml");
    std::os::unix::fs::symlink(&real, &link)
        .map_err(|e| ("grant-link".to_owned(), format!("{e}")))?;
    ensure(
        GrantStore::load_from_path(&link).is_err(),
        "grant-reject-symlink",
        "symlink grant file accepted",
    )?;
    let huge = dir.join("huge.toml");
    let file = fs::File::create(&huge).map_err(|e| ("grant-huge".to_owned(), format!("{e}")))?;
    file.set_len(MAX_GRANTS_FILE_BYTES + 1)
        .map_err(|e| ("grant-huge-len".to_owned(), format!("{e}")))?;
    ensure(
        GrantStore::load_from_path(&huge).is_err(),
        "grant-reject-oversize",
        "oversized grant file accepted",
    )
}

fn check_empty_bindings_rejected() -> CheckResult {
    let mut store = GrantStore::new();
    let key = GrantKey {
        placement_id: "p1",
        rule_id: "r1",
    };
    let mut bad_digest = make_binding(true, 0, 0);
    bad_digest.package_digest = "   ".to_owned();
    let mut bad_fp = make_binding(true, 0, 0);
    bad_fp.normalized_rule_fingerprint = String::new();
    ensure(
        store
            .set_decision(key, bad_digest, GrantDecision::Granted)
            .is_err()
            && store
                .set_decision(key, bad_fp, GrantDecision::Granted)
                .is_err(),
        "grant-reject-empty-binding",
        "empty binding accepted",
    )
}

fn check_rule_independence() -> CheckResult {
    let mut store = GrantStore::new();
    let up_b = make_binding(false, 0, 0);
    let ipc_b = make_binding(false, 0, 1);
    let up_key = GrantKey {
        placement_id: "desk-status",
        rule_id: "uptime",
    };
    let ipc_key = GrantKey {
        placement_id: "desk-status",
        rule_id: "play-pause",
    };
    let rev_up = store
        .set_decision(up_key, up_b.clone(), GrantDecision::Granted)
        .map_err(|e| ("grant-indep-up".to_owned(), format!("{e}")))?;
    store
        .set_decision(ipc_key, ipc_b.clone(), GrantDecision::Granted)
        .map_err(|e| ("grant-indep-ipc".to_owned(), format!("{e}")))?;
    let rev_deny = store.revoke_rule("desk-status", "play-pause");
    let up_ok = store.effective_decision("desk-status", "uptime", &up_b)
        == (GrantDecision::Granted, rev_up);
    let ipc_denied = store.effective_decision("desk-status", "play-pause", &ipc_b)
        == (GrantDecision::Denied, rev_deny);
    ensure(
        up_ok && ipc_denied,
        "grant-rule-independence",
        "denying IPC affected approved uptime rule",
    )
}
