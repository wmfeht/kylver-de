// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn manifest_parses_polkit_and_portal_capabilities_and_aliases() {
    let lower = ExtensionManifest::from_toml_str(
        r#"
id = "kylver.security-test"
name = "Security Test"
version = "0.1.0"
kinds = ["modal"]
capabilities = ["polkit", "portal"]
"#,
        Path::new("manifest.toml"),
    )
    .expect("parse lowercase polkit/portal capabilities");
    assert!(lower.has_capability(ExtensionCapability::Polkit));
    assert!(lower.has_capability(ExtensionCapability::Portal));

    let capabilities = [
        (ExtensionCapability::Polkit, "polkit"),
        (ExtensionCapability::Portal, "portal"),
    ];
    for (capability, name) in &capabilities {
        assert_eq!(capability.as_str(), *name);
    }
    for (capability, name) in capabilities {
        assert_eq!(capability.to_string(), name);
    }
    assert_service_domains();
    let pascal = ExtensionManifest::from_toml_str(
        r#"
id = "kylver.security-alias-test"
name = "Security Alias Test"
version = "0.1.0"
kinds = ["modal"]
capabilities = ["Polkit", "Portal"]
"#,
        Path::new("manifest.toml"),
    )
    .expect("parse PascalCase Polkit/Portal capability aliases");
    assert!(pascal.has_capability(ExtensionCapability::Polkit));
    assert!(pascal.has_capability(ExtensionCapability::Portal));

    let polkit_json =
        serde_json::to_string(&ExtensionCapability::Polkit).expect("serialize Polkit");
    let portal_json =
        serde_json::to_string(&ExtensionCapability::Portal).expect("serialize Portal");
    assert_eq!(polkit_json, "\"polkit\"");
    assert_eq!(portal_json, "\"portal\"");
}

fn assert_service_domains() {
    assert_eq!(
        ServiceDomain::Polkit.required_capability(),
        ExtensionCapability::Polkit
    );
    assert_eq!(
        ServiceDomain::Portal.required_capability(),
        ExtensionCapability::Portal
    );

    for (domain, name) in [
        (ServiceDomain::Polkit, "polkit"),
        (ServiceDomain::Portal, "portal"),
    ] {
        assert_eq!(domain.as_str(), name);
    }
}

const DENIED_SCRIPT: &str = r#"
local M = {}
function M.init()
    shell.on("*")
    return {}
end
function M.on_action(_state, action_id)
    if action_id == "polkit_snapshot" then
        shell.polkit.snapshot()
    elseif action_id == "polkit_state" then
        shell.polkit.state()
    elseif action_id == "polkit_status" then
        shell.polkit.status()
    elseif action_id == "polkit_active" then
        shell.polkit.active()
    elseif action_id == "polkit_queue" then
        shell.polkit.queue()
    elseif action_id == "polkit_respond" then
        shell.polkit.respond("cookie-1", "alice", "pw")
    elseif action_id == "polkit_submit" then
        shell.polkit.submit("cookie-1", "alice", "pw")
    elseif action_id == "polkit_cancel" then
        shell.polkit.cancel("cookie-1")
    elseif action_id == "polkit_select_identity" then
        shell.polkit.select_identity("cookie-1", "alice")
    elseif action_id == "polkit_unlock_drive" then
        shell.polkit.unlock_drive("/dev/nvme0n1p3", "Vault")
    elseif action_id == "polkit_on_change" then
        shell.polkit.on_change(function() end)
    elseif action_id == "polkit_topic" then
        shell.on("polkit.changed", function() end)
    elseif action_id == "polkit_topic_bare" then
        shell.on("polkit", function() end)
    elseif action_id == "portal_snapshot" then
        shell.portal.snapshot()
    elseif action_id == "portal_active" then
        shell.portal.active()
    elseif action_id == "portal_confirm" then
        shell.portal.confirm("req-1", { "mon-1" }, false)
    elseif action_id == "portal_cancel" then
        shell.portal.cancel("req-1")
    elseif action_id == "portal_on_change" then
        shell.portal.on_change(function() end)
    elseif action_id == "portal_topic" then
        shell.on("portal.changed", function() end)
    elseif action_id == "portal_topic_bare" then
        shell.on("portal", function() end)
    end
end
return M
"#;

#[test]
fn polkit_and_portal_capabilities_and_topics_are_denied_when_omitted() {
    let tmp = TempDir::new().expect("tempdir");
    let ext_dir = tmp.path().join("no_polkit_portal");
    write_ext(
        &ext_dir,
        ExtensionFiles {
            manifest: r#"
id = "kylver.no-polkit-portal"
name = "No Polkit Or Portal"
version = "0.1.0"
kinds = ["bar"]
capabilities = []
"#,
            init_luau: DENIED_SCRIPT,
        },
    );

    let mut mgr = load_extension(Arc::new(NoopHostBridge), &ext_dir, ManifestSource::User);

    // Even with a wildcard subscription, polkit.changed and portal.changed must not be
    // delivered without the matching capability.
    assert!(
        mgr.deliver_event("polkit.changed", serde_json::json!({ "registered": true }))
            .is_empty(),
        "polkit.changed must be gated on delivery when capability is missing"
    );
    assert!(
        mgr.deliver_event("portal.changed", serde_json::json!({ "queue_len": 1 }))
            .is_empty(),
        "portal.changed must be gated on delivery when capability is missing"
    );

    for (action_id, expected_cap) in [
        ("polkit_snapshot", "polkit"),
        ("polkit_state", "polkit"),
        ("polkit_status", "polkit"),
        ("polkit_active", "polkit"),
        ("polkit_queue", "polkit"),
        ("polkit_respond", "polkit"),
        ("polkit_submit", "polkit"),
        ("polkit_cancel", "polkit"),
        ("polkit_select_identity", "polkit"),
        ("polkit_unlock_drive", "polkit"),
        ("polkit_on_change", "polkit"),
        ("polkit_topic", "polkit"),
        ("polkit_topic_bare", "polkit"),
        ("portal_snapshot", "portal"),
        ("portal_active", "portal"),
        ("portal_confirm", "portal"),
        ("portal_cancel", "portal"),
        ("portal_on_change", "portal"),
        ("portal_topic", "portal"),
        ("portal_topic_bare", "portal"),
    ] {
        let err = mgr
            .dispatch_action(
                "kylver.no-polkit-portal",
                action_id,
                serde_json::Value::Null,
            )
            .expect_err("undeclared polkit/portal capability must be denied");
        let msg = err.to_string();
        assert!(
            msg.contains("capability denied") && msg.contains(expected_cap),
            "action `{action_id}` expected capability `{expected_cap}` denial, got: {msg}"
        );
        mgr.reload_extension("kylver.no-polkit-portal")
            .expect("reload to reset Active status");
    }
}

fn security_reply(domain: ServiceDomain, method: &str) -> HostResult<serde_json::Value> {
    match (domain, method) {
        (ServiceDomain::Polkit, "snapshot" | "state" | "status") => Ok(serde_json::json!({
            "registered": true,
            "active": null,
            "queue": [],
        })),
        (ServiceDomain::Polkit, "active") => Ok(serde_json::json!({
            "cookie": "c-1",
            "action_id": "org.freedesktop.policykit.exec",
        })),
        (ServiceDomain::Polkit, "queue") => Ok(serde_json::json!([])),
        (ServiceDomain::Polkit, "respond" | "submit") => Ok(serde_json::json!({
            "ok": true,
            "outcome": "succeeded",
        })),
        (ServiceDomain::Polkit, "cancel" | "select_identity") => Ok(serde_json::json!(true)),
        (ServiceDomain::Polkit, "unlock_drive") => {
            Ok(serde_json::json!("drive-unlock:/dev/nvme0n1p3"))
        }
        (ServiceDomain::Portal, "snapshot") => Ok(serde_json::json!({
            "active": null,
            "queue_len": 0,
        })),
        (ServiceDomain::Portal, "active") => Ok(serde_json::json!({
            "request_id": "req-42",
            "app_id": "com.obsproject.Studio",
        })),
        (ServiceDomain::Portal, "confirm" | "cancel") => Ok(serde_json::json!(true)),
        _ => Ok(serde_json::json!({ "ok": true })),
    }
}

const DISPATCH_SCRIPT: &str = r#"
local M = {}

function M.init()
    local state = { polkit_events = 0, portal_events = 0, results = {} }
    shell.polkit.on_change(function(payload, _topic, st)
        st.polkit_events = st.polkit_events + 1
        st.last_polkit = payload
    end)
    shell.portal.on_change(function(payload, _topic, st)
        st.portal_events = st.portal_events + 1
        st.last_portal = payload
    end)
    return state
end

function M.on_action(state, action_id)
    if action_id == "exercise_polkit" then
        local snap = shell.polkit.snapshot()
        local st = shell.polkit.state()
        local status = shell.polkit.status()
        local active = shell.polkit.active()
        local queue = shell.polkit.queue()
        local resp = shell.polkit.respond("c-1", "alice", "pw-1")
        local sub = shell.polkit.submit("c-1", "alice", "pw-2")
        local cancelled = shell.polkit.cancel("c-1")
        local selected = shell.polkit.select_identity("c-1", "root")
        local cookie = shell.polkit.unlock_drive("/dev/nvme0n1p3", "Vault")
        local generic = shell.polkit.call("status")
        assert(snap.registered == true)
        assert(st.registered == true)
        assert(status.registered == true)
        assert(active.cookie == "c-1")
        assert(#queue == 0)
        assert(resp.ok == true and resp.outcome == "succeeded")
        assert(sub.ok == true and sub.outcome == "succeeded")
        assert(cancelled == true)
        assert(selected == true)
        assert(cookie == "drive-unlock:/dev/nvme0n1p3")
        assert(generic.registered == true)
        state.results.polkit = true
    elseif action_id == "exercise_portal" then
        local snap = shell.portal.snapshot()
        local active = shell.portal.active()
        local confirmed = shell.portal.confirm("req-42", { "DP-1" }, true)
        local cancelled = shell.portal.cancel("req-42")
        local generic = shell.portal.call("snapshot")
        assert(snap.queue_len == 0)
        assert(active.request_id == "req-42")
        assert(confirmed == true)
        assert(cancelled == true)
        assert(generic.queue_len == 0)
        state.results.portal = true
    end
end

function M.render_modal(state)
    return ui.text(
        tostring(state.polkit_events)
            .. ":"
            .. tostring(state.portal_events)
            .. ":"
            .. tostring(state.results.polkit == true)
            .. ":"
            .. tostring(state.results.portal == true)
    )
end

return M
"#;

#[test]
fn polkit_and_portal_methods_and_topics_dispatch_through_host_bridge() {
    let (host, calls) = recording_host(security_reply);
    let tmp = TempDir::new().expect("tempdir");
    let ext_dir = tmp.path().join("polkit_portal_dispatch");
    write_ext(
        &ext_dir,
        ExtensionFiles {
            manifest: r#"
id = "kylver.security-dispatch"
name = "Security Dispatch"
version = "0.1.0"
kinds = ["modal"]
capabilities = ["polkit", "portal"]
"#,
            init_luau: DISPATCH_SCRIPT,
        },
    );

    let mut mgr = load_extension(host, &ext_dir, ManifestSource::User);

    mgr.dispatch_action(
        "kylver.security-dispatch",
        "exercise_polkit",
        serde_json::Value::Null,
    )
    .expect("exercise all shell.polkit.* methods");
    mgr.dispatch_action(
        "kylver.security-dispatch",
        "exercise_portal",
        serde_json::Value::Null,
    )
    .expect("exercise all shell.portal.* methods");

    // Verify topic delivery for both polkit.changed and portal.changed
    let polkit_notified = mgr.deliver_event(
        "polkit.changed",
        serde_json::json!({ "registered": true, "queue": [] }),
    );
    assert_eq!(polkit_notified, vec!["kylver.security-dispatch".to_owned()]);

    let portal_notified = mgr.deliver_event(
        "portal.changed",
        serde_json::json!({ "active": null, "queue_len": 1 }),
    );
    assert_eq!(portal_notified, vec!["kylver.security-dispatch".to_owned()]);

    let modal = mgr
        .render_modal("kylver.security-dispatch", &ModalCtx::default())
        .expect("render_modal");
    assert!(
        matches!(modal, ViewNode::Text { ref text, .. } if text == "1:1:true:true"),
        "unexpected modal output: {modal:?}"
    );

    // Verify every single call reached HostBridge::service_call via polkit_call / portal_call
    let recorded = calls.lock().expect("lock service_calls");

    assert_methods(&recorded);
    assert_polkit_params(&recorded);
    assert_portal_params(&recorded);
}

fn assert_methods(recorded: &[ServiceCall]) {
    let methods = recorded_methods(recorded, "kylver.security-dispatch");
    assert_eq!(
        methods,
        vec![
            (ServiceDomain::Polkit, "snapshot"),
            (ServiceDomain::Polkit, "state"),
            (ServiceDomain::Polkit, "status"),
            (ServiceDomain::Polkit, "active"),
            (ServiceDomain::Polkit, "queue"),
            (ServiceDomain::Polkit, "respond"),
            (ServiceDomain::Polkit, "submit"),
            (ServiceDomain::Polkit, "cancel"),
            (ServiceDomain::Polkit, "select_identity"),
            (ServiceDomain::Polkit, "unlock_drive"),
            (ServiceDomain::Polkit, "status"),
            (ServiceDomain::Portal, "snapshot"),
            (ServiceDomain::Portal, "active"),
            (ServiceDomain::Portal, "confirm"),
            (ServiceDomain::Portal, "cancel"),
            (ServiceDomain::Portal, "snapshot"),
        ]
    );
}

fn assert_polkit_params(recorded: &[ServiceCall]) {
    assert_eq!(
        recorded[5].params,
        serde_json::json!(["c-1", "alice", "pw-1"]),
        "respond params"
    );
    assert_eq!(
        recorded[6].params,
        serde_json::json!(["c-1", "alice", "pw-2"]),
        "submit params"
    );
    assert_eq!(
        recorded[9].params,
        serde_json::json!(["/dev/nvme0n1p3", "Vault"]),
        "unlock_drive params"
    );
}

fn assert_portal_params(recorded: &[ServiceCall]) {
    assert_eq!(
        recorded[13].params,
        serde_json::json!(["req-42", ["DP-1"], true]),
        "portal confirm params"
    );
    assert_eq!(
        recorded[14].params,
        serde_json::json!("req-42"),
        "portal cancel params"
    );
}
