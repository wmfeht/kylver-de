// SPDX-License-Identifier: MIT

use kylver_luau::ManifestSource;
use kylver_luau::desktop::FAULT_QUARANTINE_WINDOW_MS;
use kylver_luau::ext_manifest::{ArgSchema, IpcReceiveRule};
use kylver_protocol::desktop_widgets::{DesktopCapabilities, FEATURE_RETAINED_PAINTS};
use kylver_shell_core::desktop_permissions::{
    DispatchProvenance, DispatchRequest, DispatchTrigger, GrantBinding, GrantDecision, GrantKey,
    GrantStore, InboundAck, InboundCallRequest, InboundIpcRegistry, InboundRegistration,
    PEER_AUTH_CHANNEL_NAME, PlacementInteractionState, PolicyConfig, PolicyEnforcer, PolicyError,
};
use kylver_shell_core::desktop_widgets::{
    ControlCommand, CoordinatorPaths, DESKTOP_WIDGETS_CONFIG_FILE, DesktopPlaneMode,
    DesktopWidgetCoordinator, DesktopWidgetsConfig, PlacementEditorAction, WidgetHealthStatus,
    save_config_atomic,
};
use tempfile::TempDir;

use super::{CheckResult, DesktopWidgetsEditorAction, default_outputs, ensure, make_widget};

pub(super) fn apply(action: DesktopWidgetsEditorAction) -> CheckResult {
    match action {
        DesktopWidgetsEditorAction::CoordinatorZeroCostAndCaps => check_zero_cost_and_caps(),
        DesktopWidgetsEditorAction::CoordinatorOutputLockSurfaces => check_output_lock_surfaces(),
        DesktopWidgetsEditorAction::CoordinatorFaultQuarantineAndRecovery => {
            check_fault_quarantine_and_recovery()
        }
        DesktopWidgetsEditorAction::CoordinatorHotReloadDebounce => check_hot_reload_debounce(),
        DesktopWidgetsEditorAction::CoordinatorSubmitDraftConflicts => {
            check_submit_draft_conflicts()
        }
        DesktopWidgetsEditorAction::CoordinatorCancelPreservesGrantsAndIpc => {
            check_cancel_preserves_grants_and_ipc()
        }
        DesktopWidgetsEditorAction::CoordinatorPermissionsMatrix => check_permissions_matrix(),
        _ => Ok(()),
    }
}

fn empty_paths() -> CoordinatorPaths {
    CoordinatorPaths {
        config_path: None,
        grants_path: None,
        bundled_dir: None,
        user_dir: None,
    }
}

fn check_zero_cost_and_caps() -> CheckResult {
    let disabled = DesktopWidgetCoordinator::disabled();
    ensure(
        disabled.is_zero_cost() && disabled.plane_mode() == DesktopPlaneMode::Disabled,
        "coord-disabled-zero-cost",
        "disabled coordinator is not zero-cost",
    )?;
    let fp = disabled.footprint();
    ensure(
        fp.mounted_surfaces == 0 && fp.live_vms == 0 && fp.recurring_timers == 0,
        "coord-disabled-footprint",
        format!("expected zero footprint, got {fp:?}"),
    )?;

    let mut enabled_empty = DesktopWidgetCoordinator::new(
        false,
        DesktopWidgetsConfig {
            enabled: true,
            ..DesktopWidgetsConfig::default()
        },
        String::new(),
        empty_paths(),
    );
    enabled_empty.update_outputs(default_outputs());
    ensure(
        enabled_empty.is_zero_cost(),
        "coord-empty-zero-cost",
        "enabled coordinator with zero placements is not zero-cost",
    )?;

    enabled_empty.negotiate_capabilities(Some(DesktopCapabilities {
        feature_bits: FEATURE_RETAINED_PAINTS,
        max_widgets: 16,
        max_meshes: 8,
        max_tracks: 64,
        max_payload_bytes: 65_536,
    }));
    ensure(
        matches!(enabled_empty.plane_mode(), DesktopPlaneMode::Accelerated(_)),
        "coord-negotiate-accelerated",
        "capability negotiation did not enter Accelerated mode",
    )?;
    enabled_empty.negotiate_capabilities(None);
    ensure(
        matches!(
            enabled_empty.plane_mode(),
            DesktopPlaneMode::StaticCompat { .. }
        ),
        "coord-negotiate-compat",
        "missing capabilities did not fall back to StaticCompat",
    )
}

fn check_output_lock_surfaces() -> CheckResult {
    let cfg = DesktopWidgetsConfig {
        enabled: true,
        widgets: vec![make_widget("w1", "local.tide", "DP-1")],
        ..DesktopWidgetsConfig::default()
    };
    let mut coord = DesktopWidgetCoordinator::new(false, cfg, String::new(), empty_paths());
    coord.update_outputs(default_outputs());
    ensure(
        coord.footprint().mounted_surfaces == 1,
        "coord-mounts-active-surface",
        "expected 1 mounted surface for active DP-1 placement",
    )?;

    coord.set_locked(true);
    ensure(
        coord.footprint().mounted_surfaces == 0,
        "coord-lock-unmounts-surface",
        "lock did not unmount widget plane surface",
    )?;
    coord.set_locked(false);
    ensure(
        coord.footprint().mounted_surfaces == 1,
        "coord-unlock-remounts-surface",
        "unlock did not remount healthy widget plane surface",
    )?;

    coord.disable_placement("w1");
    ensure(
        coord.is_zero_cost(),
        "coord-disable-zero-cost",
        "disabling last placement did not drop surface to zero-cost",
    )?;
    ensure(
        coord.output_input_region("DP-1").is_empty(),
        "coord-empty-input-region",
        "disabled coordinator returned non-empty input region",
    )
}

fn check_fault_quarantine_and_recovery() -> CheckResult {
    let cfg = DesktopWidgetsConfig {
        enabled: true,
        widgets: vec![make_widget("w1", "local.tide", "DP-1")],
        ..DesktopWidgetsConfig::default()
    };
    let mut coord = DesktopWidgetCoordinator::new(false, cfg, String::new(), empty_paths());
    coord.update_outputs(default_outputs());

    let q1 = coord.record_instance_fault("w1", "boom-1", 1_000);
    let q2 = coord.record_instance_fault("w1", "boom-2", 10_000);
    let q3 = coord.record_instance_fault("w1", "boom-3", 1_000 + FAULT_QUARANTINE_WINDOW_MS);
    ensure(
        !q1 && !q2 && q3,
        "coord-quarantine-3-in-30s",
        format!("unexpected quarantine flags: ({q1}, {q2}, {q3})"),
    )?;
    ensure(
        matches!(
            coord.health_record("w1").map(|r| &r.status),
            Some(WidgetHealthStatus::Quarantined { .. })
        ),
        "coord-quarantine-status",
        "expected Quarantined status after 3 faults in 30s",
    )?;
    ensure(
        coord.retry_placement("w1")
            && matches!(
                coord.health_record("w1").map(|r| &r.status),
                Some(WidgetHealthStatus::Healthy)
            ),
        "coord-retry-recovers",
        "retry_placement did not restore Healthy status",
    )?;

    let _ = coord.record_instance_fault("w1", "old-1", 1_000);
    let _ = coord.record_instance_fault("w1", "old-2", 2_000);
    let expired = coord.record_instance_fault("w1", "late-3", 3_000 + FAULT_QUARANTINE_WINDOW_MS);
    ensure(
        !expired,
        "coord-quarantine-window-expires",
        "fault outside 30s window still triggered quarantine",
    )
}

fn check_hot_reload_debounce() -> CheckResult {
    let mut coord = DesktopWidgetCoordinator::new(
        false,
        DesktopWidgetsConfig::default(),
        String::new(),
        empty_paths(),
    );
    coord.schedule_hot_reload("local.tide", 100);
    coord.schedule_hot_reload("local.tide", 150);
    ensure(
        coord.take_due_hot_reloads(299).is_empty(),
        "hot-reload-debounce-wait",
        "hot reload fired before debounce deadline",
    )?;
    ensure(
        coord.take_due_hot_reloads(300) == vec!["local.tide".to_owned()],
        "hot-reload-debounce-fire",
        "hot reload did not fire at debounce deadline",
    )
}

fn submit_draft(
    coord: &mut DesktopWidgetCoordinator,
    args: &[String],
    now_ms: u64,
) -> Result<serde_json::Value, String> {
    coord.handle_control_command(ControlCommand {
        target: "desktop-widgets",
        action: "submit-draft",
        args,
        now_ms,
        peer_authenticated: true,
    })
}

fn check_submit_draft_conflicts() -> CheckResult {
    let dir = TempDir::new().map_err(|e| ("tempdir".to_owned(), e.to_string()))?;
    let cfg_path = dir.path().join(DESKTOP_WIDGETS_CONFIG_FILE);
    let mut cfg = DesktopWidgetsConfig {
        enabled: true,
        widgets: vec![make_widget("w1", "local.tide", "DP-1")],
        ..DesktopWidgetsConfig::default()
    };
    let digest =
        save_config_atomic(&cfg_path, &cfg).map_err(|e| ("save-cfg".to_owned(), e.to_string()))?;
    let mut coord = DesktopWidgetCoordinator::new(
        false,
        cfg.clone(),
        digest,
        CoordinatorPaths {
            config_path: Some(cfg_path.clone()),
            grants_path: None,
            bundled_dir: None,
            user_dir: None,
        },
    );
    coord.update_outputs(default_outputs());

    cfg.widgets[0].opacity = 0.3;
    save_config_atomic(&cfg_path, &cfg).map_err(|e| ("save-ext".to_owned(), e.to_string()))?;

    let mut draft = cfg.clone();
    draft.widgets[0].opacity = 0.8;
    let draft_json =
        serde_json::to_string(&draft).map_err(|e| ("draft-json".to_owned(), e.to_string()))?;
    ensure(
        submit_draft(&mut coord, std::slice::from_ref(&draft_json), 100).is_err(),
        "submit-draft-blocks-modified",
        "submit-draft ignored external modification",
    )?;
    let keep = [draft_json.clone(), "keep_draft".to_owned()];
    submit_draft(&mut coord, &keep, 101).map_err(|e| ("submit-draft-keep".to_owned(), e))?;

    std::fs::remove_file(&cfg_path).map_err(|e| ("rm-cfg".to_owned(), e.to_string()))?;
    ensure(
        submit_draft(&mut coord, std::slice::from_ref(&draft_json), 102).is_err(),
        "submit-draft-blocks-removed",
        "submit-draft ignored externally removed config file",
    )?;
    submit_draft(&mut coord, &keep, 103)
        .map_err(|e| ("submit-draft-keep-removed".to_owned(), e))?;
    Ok(())
}

fn check_cancel_preserves_grants_and_ipc() -> CheckResult {
    let cfg = DesktopWidgetsConfig {
        enabled: true,
        widgets: vec![make_widget("w1", "local.tide", "DP-1")],
        ..DesktopWidgetsConfig::default()
    };
    let mut coord = DesktopWidgetCoordinator::new(false, cfg, String::new(), empty_paths());
    coord.update_outputs(default_outputs());
    let _ = coord.dispatch_editor_action(PlacementEditorAction::EnterEditor);
    let _ = coord.dispatch_editor_action(PlacementEditorAction::RemoveWidget {
        id: "w1".to_owned(),
    });
    let cancel_effects = coord.dispatch_editor_action(PlacementEditorAction::Cancel);
    ensure(
        coord.footprint().mounted_surfaces == 1,
        "coord-cancel-keeps-surface",
        "Cancel unmounted live output surface",
    )?;
    ensure(
        !cancel_effects
            .iter()
            .any(|e| matches!(e, kylver_shell_core::desktop_widgets::PlacementEditorEffect::RemoveGrantsForPlacement { .. })),
        "coord-cancel-keeps-grants",
        "Cancel emitted RemoveGrantsForPlacement",
    )
}

fn check_permissions_matrix() -> CheckResult {
    let rev = check_grant_digest_reconcile()?;
    check_policy_lock_blocks(rev)?;
    check_inbound_inactive_states()
}

fn check_grant_digest_reconcile() -> Result<u64, (String, String)> {
    let mut grants = GrantStore::new();
    let binding_v1 = GrantBinding {
        origin: ManifestSource::Bundled,
        package_digest: "pkg-v1".to_owned(),
        normalized_rule_fingerprint: "fp-1".to_owned(),
    };
    let rev = grants
        .set_decision(
            GrantKey {
                placement_id: "w1",
                rule_id: "set-units",
            },
            binding_v1.clone(),
            GrantDecision::Granted,
        )
        .map_err(|e| ("grant-set".to_owned(), e.to_string()))?;
    let binding_v2 = GrantBinding {
        package_digest: "pkg-v2".to_owned(),
        ..binding_v1
    };
    let changed = grants.reconcile_binding("w1", "set-units", &binding_v2);
    ensure(
        changed
            && grants.effective_decision("w1", "set-units", &binding_v2).0
                != GrantDecision::Granted,
        "digest-change-reconciles-grant",
        "package_digest change kept stale grant active",
    )?;
    Ok(rev)
}

fn check_policy_lock_blocks(grant_revision: u64) -> CheckResult {
    let mut policy = PolicyEnforcer::new(PolicyConfig::default());
    policy.activate_placement("w1", 1);
    policy.set_locked(true);
    ensure(
        policy.issue_activation_token("w1", 1, "btn").is_none(),
        "lock-blocks-token",
        "issued token while locked",
    )?;
    policy.set_locked(false);
    let tok = policy
        .issue_activation_token("w1", 1, "btn")
        .ok_or_else(|| {
            (
                "unlock-token".to_owned(),
                "failed to issue token after unlock".to_owned(),
            )
        })?;
    let req = DispatchRequest {
        placement_id: "w1".to_owned(),
        package_id: "local.tide".to_owned(),
        generation: 1,
        rule_id: "play".to_owned(),
        effect_key: "t1".to_owned(),
        node_key: Some("btn".to_owned()),
        timer_revision: None,
        trigger: DispatchTrigger::Activate,
        min_interval_ms: 100,
        grant_decision: GrantDecision::Granted,
        grant_revision,
    };
    policy.set_locked(true);
    let locked_res = policy.authorize_dispatch(&req, DispatchProvenance::Activation(tok), 200);
    ensure(
        matches!(locked_res, Err(PolicyError::Locked)),
        "lock-blocks-dispatch",
        format!("expected Locked error, got {locked_res:?}"),
    )
}

fn check_inbound_inactive_states() -> CheckResult {
    let mut inbound = InboundIpcRegistry::new(100);
    inbound
        .register_action(InboundRegistration {
            placement_id: "w1",
            rule: IpcReceiveRule {
                id: "set-units".to_owned(),
                action: "set-units".to_owned(),
                callers: vec!["kylverctl".to_owned()],
                args: vec![ArgSchema::Enum {
                    values: vec!["short".to_owned(), "long".to_owned()],
                }],
                reason: String::new(),
            },
            subscribed: true,
            granted: true,
        })
        .map_err(|e| ("inbound-reg".to_owned(), e.to_string()))?;
    for state in [
        PlacementInteractionState::Locked,
        PlacementInteractionState::Editing,
        PlacementInteractionState::Parked,
    ] {
        inbound.set_placement_state("w1", state);
        let ack = inbound.submit(&InboundCallRequest {
            endpoint: "desktop.w1".to_owned(),
            action: "set-units".to_owned(),
            caller_channel: PEER_AUTH_CHANNEL_NAME.to_owned(),
            peer_authenticated: true,
            args: vec!["short".to_owned()],
            payload_bytes: 5,
            now_ms: 500,
        });
        ensure(
            matches!(ack, InboundAck::Denied { .. }),
            "inbound-blocked-when-inactive",
            format!("expected Denied in state {state:?}, got {ack:?}"),
        )?;
    }
    Ok(())
}
