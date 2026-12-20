// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn lock_capability_parses_in_manifest_and_gates_shell_lock_api() {
    assert_lock_manifest();
    let tmp = TempDir::new().expect("tempdir");
    assert_lock_denied(tmp.path());
    assert_lock_allowed(tmp.path());
}

fn assert_lock_manifest() {
    let manifest_lower = ExtensionManifest::from_toml_str(
        r#"
id = "kylver.lock-status"
name = "Lock Status"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["lock"]
"#,
        Path::new("manifest.toml"),
    )
    .expect("lowercase lock capability parses");
    assert!(manifest_lower.has_capability(ExtensionCapability::Lock));
    assert_eq!(ExtensionCapability::Lock.as_str(), "lock");
    assert_eq!(ExtensionCapability::Lock.to_string(), "lock");

    assert_lock_domain();
    let manifest_pascal = ExtensionManifest::from_toml_str(
        r#"
id = "kylver.lock-pascal"
name = "Lock Pascal"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["Lock"]
"#,
        Path::new("manifest.toml"),
    )
    .expect("PascalCase Lock capability parses");
    assert!(manifest_pascal.has_capability(ExtensionCapability::Lock));
    assert_eq!(
        serde_json::to_string(&ExtensionCapability::Lock).expect("serialize Lock"),
        "\"lock\""
    );
}

fn assert_lock_domain() {
    assert_eq!(
        ServiceDomain::Lock.required_capability(),
        ExtensionCapability::Lock
    );
    assert_eq!(ServiceDomain::Lock.as_str(), "lock");
}

const DENIED_SCRIPT: &str = r#"
local M = {}

function M.init()
    shell.on("*", function() end)
    return {}
end

function M.on_action(_state, action_id)
    if action_id == "status" then
        return shell.lock.status()
    elseif action_id == "is_locked" then
        return shell.lock.is_locked()
    elseif action_id == "lock" then
        return shell.lock.lock()
    elseif action_id == "on_change" then
        shell.lock.on_change(function() end)
    elseif action_id == "on_topic" then
        shell.on("lock.changed", function() end)
    elseif action_id == "on_topic_bare" then
        shell.on("lock", function() end)
    end
end

return M
"#;

fn assert_lock_denied(root: &Path) {
    let denied_dir = root.join("denied-lock");
    write_ext(
        &denied_dir,
        ExtensionFiles {
            manifest: r#"
id = "kylver.lock-denied"
name = "Lock Denied"
version = "0.1.0"
kinds = ["service"]
capabilities = []
"#,
            init_luau: DENIED_SCRIPT,
        },
    );
    let mut mgr_denied =
        load_extension(Arc::new(NoopHostBridge), &denied_dir, ManifestSource::User);
    assert!(
        mgr_denied
            .deliver_event("lock.changed", serde_json::json!({ "locked": true }))
            .is_empty(),
        "lock.changed must not be delivered even over wildcard without lock capability"
    );
    for action in [
        "status",
        "is_locked",
        "lock",
        "on_change",
        "on_topic",
        "on_topic_bare",
    ] {
        let err = mgr_denied
            .dispatch_action("kylver.lock-denied", action, serde_json::Value::Null)
            .expect_err("missing lock capability must fail");
        let msg = err.to_string();
        assert!(
            msg.contains("capability denied") && msg.contains("'lock'"),
            "expected lock capability denial for {action}, got: {msg}"
        );
        mgr_denied
            .reload_extension("kylver.lock-denied")
            .expect("reload to reset Active status");
    }
}

fn lock_reply(domain: ServiceDomain, method: &str) -> HostResult<serde_json::Value> {
    match (domain, method) {
        (ServiceDomain::Lock, "status") => Ok(serde_json::json!({
            "locked": false,
            "dpms_on": true,
            "phase": "unlocked",
        })),
        (ServiceDomain::Lock, "is_locked") => Ok(serde_json::json!(false)),
        (ServiceDomain::Lock, "lock") => Ok(serde_json::json!(true)),
        _ => Err(HostError::Unsupported(format!(
            "{}.{}",
            domain.as_str(),
            method
        ))),
    }
}

const ALLOWED_SCRIPT: &str = r#"
local M = {}

function M.init()
    local state = { changes = 0 }
    shell.lock.on_change(function(_payload, _topic, st)
        st.changes = st.changes + 1
    end)
    return state
end

function M.on_action(_state, action_id)
    if action_id == "exercise" then
        assert(shell.lock.authenticate == nil, "PAM/password API must never be exposed")
        assert(shell.lock.unlock == nil, "unlock API must never be exposed")
        local st = shell.lock.status()
        assert(st.locked == false and st.phase == "unlocked")
        assert(shell.lock.is_locked() == false)
        assert(shell.lock.lock() == true)
    end
end

function M.render_bar(state, _ctx)
    return ui.text(tostring(state.changes))
end

return M
"#;

fn assert_lock_allowed(root: &Path) {
    let allowed_dir = root.join("allowed-lock");
    write_ext(
        &allowed_dir,
        ExtensionFiles {
            manifest: r#"
id = "kylver.lock-allowed"
name = "Lock Allowed"
version = "0.1.0"
kinds = ["bar"]
capabilities = ["lock"]
"#,
            init_luau: ALLOWED_SCRIPT,
        },
    );
    let (host, calls) = recording_host(lock_reply);
    let mut mgr_ok = load_extension(host, &allowed_dir, ManifestSource::Bundled);
    mgr_ok
        .dispatch_action("kylver.lock-allowed", "exercise", serde_json::Value::Null)
        .expect("exercise shell.lock.*");

    let notified = mgr_ok.deliver_event(
        "lock.changed",
        serde_json::json!({ "locked": true, "secure": true }),
    );
    assert_eq!(notified, vec!["kylver.lock-allowed".to_owned()]);

    let bar = mgr_ok
        .render_bar("kylver.lock-allowed", &MonitorCtx::default())
        .expect("render_bar");
    assert!(
        matches!(bar, ViewNode::Text { ref text, .. } if text == "1"),
        "expected 1 lock.changed delivery, got {bar:?}"
    );

    let calls = calls.lock().expect("lock calls");
    let recorded = recorded_methods(&calls, "kylver.lock-allowed");
    assert_eq!(
        recorded,
        vec![
            (ServiceDomain::Lock, "status"),
            (ServiceDomain::Lock, "is_locked"),
            (ServiceDomain::Lock, "lock"),
        ]
    );
}
