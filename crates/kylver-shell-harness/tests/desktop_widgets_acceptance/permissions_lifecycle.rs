// SPDX-License-Identifier: MIT

use kylver_luau::ExtensionManifest;
use kylver_luau::desktop::{
    DesktopClock, DesktopModuleBundle, DesktopThemeSnapshot, DesktopValue, DesktopWidgetInstance,
    QueuedEvent,
};
use kylver_shell_core::desktop_permissions::{
    DispatchProvenance, DispatchRequest, DispatchResultMeta, DispatchTrigger, GrantDecision,
    PolicyConfig, PolicyEnforcer,
};
use kylver_shell_core::desktop_widgets::{
    CoordinatorPaths, DesktopWidgetCoordinator, DesktopWidgetsConfig,
};

use super::{base_context, mount_bundled};

const BASE_UNIX: i64 = 1_798_828_976;

fn sample_theme() -> DesktopThemeSnapshot {
    DesktopThemeSnapshot::from_snapshot(&kylver_tokens::ThemeStore::default().snapshot())
}

fn assert_invalid_manifests_rejected() {
    let bare_proc = r#"
id = "local.bad-proc"
name = "Bad"
version = "1.0.0"
entry = "init.luau"
kinds = ["desktop"]
capabilities = ["ui", "process"]
[desktop]
api = 1
preferred_size = [100, 100]
min_size = [80, 80]
"#;
    assert!(
        ExtensionManifest::from_toml_str(bare_proc, std::path::Path::new("manifest.toml")).is_err()
    );

    let wildcard_ipc = r#"
id = "local.bad-ipc"
name = "Bad"
version = "1.0.0"
entry = "init.luau"
kinds = ["desktop"]
capabilities = ["ui", "ipc"]
[desktop]
api = 1
preferred_size = [100, 100]
min_size = [80, 80]
[[permissions.ipc.call]]
id = "any"
target = "*"
action = "play-pause"
trigger = "activate"
timeout_ms = 500
min_interval_ms = 250
"#;
    assert!(
        ExtensionManifest::from_toml_str(wildcard_ipc, std::path::Path::new("manifest.toml"))
            .is_err()
    );
}

fn ipc_request(rule_id: &str, decision: GrantDecision) -> DispatchRequest {
    DispatchRequest {
        placement_id: "desk-1".to_owned(),
        package_id: "local.desk".to_owned(),
        generation: 1,
        rule_id: rule_id.to_owned(),
        effect_key: "transport".to_owned(),
        node_key: Some("btn".to_owned()),
        timer_revision: None,
        trigger: DispatchTrigger::Activate,
        min_interval_ms: 250,
        grant_decision: decision,
        grant_revision: 1,
    }
}

#[test]
fn manifest_scopes_reject_unscoped_caps_wildcards_and_forged_triggers() {
    assert_invalid_manifests_rejected();

    let mut policy = PolicyEnforcer::new(PolicyConfig::default());
    policy.activate_placement("desk-1", 1);

    assert!(
        policy
            .authorize_dispatch(
                &ipc_request("play-pause", GrantDecision::Granted),
                DispatchProvenance::ForgedTag,
                1_000,
            )
            .is_err()
    );
    assert!(
        policy
            .authorize_dispatch(
                &ipc_request("play-pause", GrantDecision::Denied),
                DispatchProvenance::FrameTick,
                1_100,
            )
            .is_err()
    );

    let timer_token = policy
        .issue_timer_token(kylver_shell_core::desktop_permissions::TimerTokenParams {
            placement_id: "desk-1",
            generation: 1,
            timer_key: "refresh",
            revision: 1,
        })
        .expect("timer token");
    let ticket = policy
        .authorize_dispatch(
            &DispatchRequest {
                placement_id: "desk-1".to_owned(),
                package_id: "local.desk".to_owned(),
                generation: 1,
                rule_id: "uptime".to_owned(),
                effect_key: "sample".to_owned(),
                node_key: None,
                timer_revision: Some(1),
                trigger: DispatchTrigger::Timer {
                    timer_key: "refresh".to_owned(),
                },
                min_interval_ms: 60_000,
                grant_decision: GrantDecision::Granted,
                grant_revision: 1,
            },
            DispatchProvenance::Timer(timer_token),
            61_000,
        )
        .expect("approved uptime rule still works while IPC is denied");
    policy.revoke_rule("desk-1", "uptime");
    assert!(ticket.is_cancelled());
    assert!(!policy.accept_result(
        &ticket,
        DispatchResultMeta {
            current_grant_revision: 1,
            outcome: kylver_shell_core::desktop_permissions::AuditOutcome::Cancelled,
            now_ms: 61_010,
            timing_ms: 10,
            byte_count: 0,
        }
    ));
    assert!(!policy.audit_log().entries().is_empty());
}

#[test]
fn callback_races_one_shot_replace_and_surviving_sibling_clock() {
    let one_shot_src = r#"
return {
    init = function() return { count = 0, show = true }, {} end,
    subscriptions = function() return {} end,
    update = function(m, msg)
        if msg.tag == "Arm" then
            return m, { { kind = "after", key = "hide", delay_ms = 500, tag = "Hide" } }
        elseif msg.tag == "Hide" then
            return { count = m.count + 1, show = false }, {}
        end
        return m, {}
    end,
    view = function(m)
        local children = {}
        if m.show then
            table.insert(children, { kind = "button", key = "arm", box = { 0, 0, 80, 40 }, label = "Arm", on_activate = { tag = "Arm" } })
        end
        return { kind = "scene", key = "root", box = { 0, 0, 100, 100 }, children = children }
    end,
}
"#;
    let bundle = DesktopModuleBundle::compile_from_source("local.oneshot", one_shot_src)
        .expect("compile one-shot");
    let (mut inst, _) =
        DesktopWidgetInstance::mount("os-1", bundle, base_context(BASE_UNIX, sample_theme()), 0)
            .expect("mount");
    inst.dispatch_event(
        QueuedEvent::Activate {
            node_key: "arm".to_owned(),
            tag: "Arm".to_owned(),
        },
        100,
    )
    .expect("first arm");
    inst.dispatch_event(
        QueuedEvent::Activate {
            node_key: "arm".to_owned(),
            tag: "Arm".to_owned(),
        },
        300,
    )
    .expect("replace arm");
    assert_eq!(inst.one_shots().len(), 1);
    assert!(inst.fire_due_one_shots(600).is_empty());
    let due = inst.fire_due_one_shots(900);
    assert_eq!(due.len(), 1);
    inst.dispatch_event(due.into_iter().next().expect("due"), 900)
        .expect("fire hide");
    assert_eq!(
        inst.model().as_record().expect("record").get("count"),
        Some(&DesktopValue::Number(1.0))
    );
    assert!(inst.fire_due_one_shots(2_000).is_empty());

    let c1 = mount_bundled(
        "kylver.tide",
        "clock-a",
        1,
        base_context(BASE_UNIX, sample_theme()),
    );
    let c2 = mount_bundled(
        "kylver.tide",
        "clock-b",
        1,
        base_context(BASE_UNIX, sample_theme()),
    );
    drop(c1);
    assert_eq!(c2.live_timer_count(), 1);
}

#[test]
fn calendar_dst_fold_and_suspend_resume_avoid_replay_storms() {
    let mut tide = mount_bundled(
        "kylver.tide",
        "tide-dst",
        1,
        base_context(BASE_UNIX, sample_theme()),
    );
    tide.set_visible(false, 1_000, None);
    tide.set_visible(
        true,
        3_600_000,
        Some(DesktopClock {
            unix_s: BASE_UNIX + 3_600,
            time: "01:30:00".to_owned(),
            weekday: "Sunday".to_owned(),
            date: "7 Nov".to_owned(),
            timezone: Some("America/New_York".to_owned()),
        }),
    );
    assert_eq!(tide.live_timer_count(), 1);
    assert!(tide.queued_len() <= 1);
    let mut coord = DesktopWidgetCoordinator::new(
        false,
        DesktopWidgetsConfig::default(),
        String::new(),
        CoordinatorPaths {
            config_path: None,
            grants_path: None,
            bundled_dir: None,
            user_dir: None,
        },
    );
    assert!(coord.is_zero_cost());
    coord.set_locked(true);
    assert!(coord.is_zero_cost());
    coord.set_locked(false);
    assert!(coord.is_zero_cost());
}
