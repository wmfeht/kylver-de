// SPDX-License-Identifier: MIT

use kylver_core::Size;
use kylver_protocol::ipc::RuleCommand;
use kylver_tokens::{
    hdr::MatchPattern,
    rules::{TransparencyMode, TransparencyRuleSection, WindowRuleMatch},
};
use smithay::reexports::wayland_server::Display;

use super::*;

#[test]
fn rules_ipc_upsert_list_inspect_clear_and_suppress_preserve_siblings() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let sys_dir = tmp.path().join("sys");
    let user_dir = tmp.path().join("user");
    fs::create_dir_all(&sys_dir).expect("mkdir sys");
    fs::create_dir_all(&user_dir).expect("mkdir user");

    fs::write(
        sys_dir.join("bundled-portal.toml"),
        r#"
[match]
app_id = { mode = "exact", value = "xdg-desktop-portal-gtk" }

[placement]
floating = true
centered = true
"#,
    )
    .expect("write bundled");
    fs::write(
        user_dir.join("mixed.toml"),
        r#"
[rule]
id = "mixed"

[match]
app_id = { mode = "exact", value = "org.example.Mixed" }

[placement]
floating = true
"#,
    )
    .expect("write mixed");

    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-ipc-rules-test".to_owned(),
        Size::new(1280, 720),
        true,
        None,
        None,
        None,
    )
    .expect("state");
    state.reload_rules_from_dirs(vec![sys_dir, user_dir.clone()], Some(user_dir.clone()));

    let DispatchOutcome::Immediate(ControlResponse::Ok {
        data: Some(list_data),
        ..
    }) = handle_request(
        &mut state,
        ControlRequest::Rules {
            command: RuleCommand::List,
        },
    )
    else {
        panic!("expected rules list ok");
    };
    assert_eq!(list_data["rules"].as_array().expect("rules").len(), 2);

    // New rule without match criteria must fail cleanly.
    let DispatchOutcome::Immediate(ControlResponse::Err { .. }) = handle_request(
        &mut state,
        ControlRequest::Rules {
            command: RuleCommand::TransparencyUpsert {
                id: "invalid-new".to_owned(),
                label: None,
                priority: None,
                enabled: Some(true),
                matcher: None,
                transparency: TransparencyRuleSection::default(),
            },
        },
    ) else {
        panic!("new rule without matcher must be rejected");
    };

    // Add [transparency] onto existing mixed.toml (preserves [placement]).
    let DispatchOutcome::Immediate(ControlResponse::Ok { .. }) = handle_request(
        &mut state,
        ControlRequest::Rules {
            command: RuleCommand::TransparencyUpsert {
                id: "mixed".to_owned(),
                label: Some("Mixed".to_owned()),
                priority: None,
                enabled: Some(true),
                matcher: None,
                transparency: TransparencyRuleSection {
                    mode: Some(TransparencyMode::Compositor),
                    opacity: Some(0.85),
                    unfocused_multiplier: Some(0.9),
                    blur: Some(true),
                    fullscreen_exempt: true,
                },
            },
        },
    ) else {
        panic!("upsert mixed must succeed");
    };

    let DispatchOutcome::Immediate(ControlResponse::Ok {
        data: Some(inspected),
        ..
    }) = handle_request(
        &mut state,
        ControlRequest::Rules {
            command: RuleCommand::Inspect {
                id: "mixed".to_owned(),
            },
        },
    )
    else {
        panic!("inspect mixed must succeed");
    };
    assert!(!inspected["config"]["placement"].is_null());
    assert!(!inspected["config"]["transparency"].is_null());

    // Clear [transparency] from mixed.toml -> file & [placement] remain intact.
    let DispatchOutcome::Immediate(ControlResponse::Ok { .. }) = handle_request(
        &mut state,
        ControlRequest::Rules {
            command: RuleCommand::TransparencyClear {
                id: "mixed".to_owned(),
            },
        },
    ) else {
        panic!("clear mixed must succeed");
    };
    assert!(user_dir.join("mixed.toml").is_file());
    let mixed_after = state
        .rules_store
        .rules()
        .iter()
        .find(|r| r.id() == "mixed")
        .expect("mixed retained");
    assert!(mixed_after.config.placement.is_some());
    assert!(mixed_after.config.transparency.is_none());

    // Create and clear a user-only rule -> file deleted.
    let _ = handle_request(
        &mut state,
        ControlRequest::Rules {
            command: RuleCommand::TransparencyUpsert {
                id: "foot-glass".to_owned(),
                label: None,
                priority: None,
                enabled: Some(true),
                matcher: Some(Box::new(WindowRuleMatch {
                    app_id: Some(MatchPattern::Exact("foot".to_owned())),
                    ..WindowRuleMatch::default()
                })),
                transparency: TransparencyRuleSection {
                    mode: Some(TransparencyMode::Native),
                    blur: Some(true),
                    ..TransparencyRuleSection::default()
                },
            },
        },
    );
    assert!(user_dir.join("foot-glass.toml").is_file());
    let _ = handle_request(
        &mut state,
        ControlRequest::Rules {
            command: RuleCommand::TransparencyClear {
                id: "foot-glass".to_owned(),
            },
        },
    );
    assert!(!user_dir.join("foot-glass.toml").exists());

    // Suppress bundled rule -> enabled = false override written to user dir.
    let _ = handle_request(
        &mut state,
        ControlRequest::Rules {
            command: RuleCommand::Suppress {
                id: "bundled-portal".to_owned(),
            },
        },
    );
    let portal = state
        .rules_store
        .rules()
        .iter()
        .find(|r| r.id() == "bundled-portal")
        .expect("portal present");
    assert!(!portal.enabled());
}
