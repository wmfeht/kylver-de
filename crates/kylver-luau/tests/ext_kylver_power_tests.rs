//! Integration tests for the bundled `kylver.power` `--!strict` Luau extension's Session footer
//! strip, capability gating, and unified session confirmation delegation.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use kylver_luau::{
    ButtonVariant, ExtensionManager, HostBridge, HostError, HostResult, PanelCtx, ProcessRunOutput,
    ProcessRunRequest, ProcessSpawnRequest, ServiceDomain, UiCommand, ViewNode,
};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug)]
struct MockCapabilities {
    can_suspend: bool,
    can_reboot: bool,
    can_poweroff: bool,
}

impl Default for MockCapabilities {
    fn default() -> Self {
        Self {
            can_suspend: true,
            can_reboot: true,
            can_poweroff: true,
        }
    }
}

struct PowerMockState {
    battery_present: bool,
    capabilities: MockCapabilities,
    fail_capabilities_query: bool,
    toggle_panel_visible: Option<bool>,
    service_calls: Vec<(ServiceDomain, String, Value)>,
    ui_commands: Vec<UiCommand>,
    process_calls: Vec<String>,
}

impl Default for PowerMockState {
    fn default() -> Self {
        Self {
            battery_present: true,
            capabilities: MockCapabilities::default(),
            fail_capabilities_query: false,
            toggle_panel_visible: None,
            service_calls: Vec::new(),
            ui_commands: Vec::new(),
            process_calls: Vec::new(),
        }
    }
}

#[derive(Default)]
struct PowerMockBridge {
    state: Mutex<PowerMockState>,
}

impl PowerMockBridge {
    fn with_capabilities(capabilities: MockCapabilities) -> Self {
        Self {
            state: Mutex::new(PowerMockState {
                capabilities,
                ..PowerMockState::default()
            }),
        }
    }

    fn with_failing_capabilities() -> Self {
        Self {
            state: Mutex::new(PowerMockState {
                fail_capabilities_query: true,
                ..PowerMockState::default()
            }),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, PowerMockState> {
        self.state.lock().expect("lock power mock state")
    }

    fn clear_records(&self) {
        let mut s = self.lock_state();
        s.service_calls.clear();
        s.ui_commands.clear();
        s.process_calls.clear();
    }
}

impl HostBridge for PowerMockBridge {
    fn ui_command(&self, _ext_id: &str, command: UiCommand) -> HostResult<Value> {
        let mut s = self.lock_state();
        let visible = if matches!(command, UiCommand::TogglePanel { .. }) {
            s.toggle_panel_visible
        } else {
            None
        };
        s.ui_commands.push(command);
        if let Some(v) = visible {
            Ok(json!({ "ok": true, "visible": v }))
        } else {
            Ok(json!({ "ok": true }))
        }
    }

    fn process_run(
        &self,
        _ext_id: &str,
        request: ProcessRunRequest,
    ) -> HostResult<ProcessRunOutput> {
        self.lock_state()
            .process_calls
            .push(format!("run:{}", request.program));
        Err(HostError::Unsupported(
            "kylver.power must never spawn subprocesses".to_owned(),
        ))
    }

    fn process_spawn(&self, _ext_id: &str, request: ProcessSpawnRequest) -> HostResult<u32> {
        self.lock_state()
            .process_calls
            .push(format!("spawn:{}", request.program));
        Err(HostError::Unsupported(
            "kylver.power must never spawn subprocesses".to_owned(),
        ))
    }

    fn service_call(
        &self,
        _ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        params: Value,
    ) -> HostResult<Value> {
        let mut s = self.lock_state();
        s.service_calls
            .push((domain, method.to_owned(), params.clone()));

        if domain != ServiceDomain::Power {
            return Ok(json!({ "ok": true }));
        }

        match method {
            "state" => Ok(json!({
                "available": true,
                "on_battery": s.battery_present,
                "battery": {
                    "is_present": s.battery_present,
                    "percentage": if s.battery_present { 74.0 } else { 0.0 },
                    "state": if s.battery_present { "discharging" } else { "unknown" },
                    "time_to_empty": if s.battery_present { 14_400 } else { 0 },
                    "time_to_full": 0,
                    "energy": 44.0,
                    "energy_rate": 8.5,
                    "energy_full": 60.0,
                    "energy_full_design": 62.0,
                    "capacity": 96.8
                },
                "power_profiles": {
                    "available": true,
                    "active_profile": "balanced",
                    "profiles": ["power-saver", "balanced", "performance"]
                },
                "usage_24h": [],
                "charge_limit_enabled": false,
                "charge_limit_percent": 80
            })),
            "profiles" => Ok(json!(["power-saver", "balanced", "performance"])),
            "active_profile" => Ok(Value::String("balanced".to_owned())),
            "capabilities" => {
                if s.fail_capabilities_query {
                    return Err(HostError::Unsupported("power.capabilities".to_owned()));
                }
                Ok(json!({
                    "can_suspend": s.capabilities.can_suspend,
                    "can_reboot": s.capabilities.can_reboot,
                    "can_poweroff": s.capabilities.can_poweroff,
                }))
            }
            "session_action" => Ok(json!({ "ok": true, "dispatched": params })),
            _ => Ok(json!({ "ok": true })),
        }
    }
}

fn bundled_extensions_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")
}

fn load_manager(bridge: Arc<PowerMockBridge>) -> ExtensionManager {
    let mut mgr = ExtensionManager::with_dirs(
        bridge as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    );
    let errs = mgr.discover_and_load();
    assert!(
        errs.is_empty(),
        "bundled extensions must load cleanly: {errs:?}"
    );
    mgr
}

fn default_panel_ctx() -> PanelCtx {
    PanelCtx {
        monitor_name: "DP-1".to_owned(),
        panel_id: Some("kylver.power".to_owned()),
        width: 330.0,
        max_height: 640.0,
        font_scale: 1.0,
        reduce_motion: false,
    }
}

fn find_node_by_key<'a>(node: &'a ViewNode, target_key: &str) -> Option<&'a ViewNode> {
    let key_match = match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Grid { props, .. }
        | ViewNode::Box { props, .. }
        | ViewNode::Button { props, .. }
        | ViewNode::SectionHeader { props, .. }
        | ViewNode::Separator { props, .. }
        | ViewNode::Text { props, .. } => props.events.key.as_deref() == Some(target_key),
        _ => false,
    };
    if key_match {
        return Some(node);
    }
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                if let Some(found) = find_node_by_key(child, target_key) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

#[test]
fn kylver_power_panel_renders_session_footer_strip_with_all_five_actions_and_tooltips() {
    let bridge = Arc::new(PowerMockBridge::default());
    let mut mgr = load_manager(Arc::clone(&bridge));

    // Verify capabilities were queried during init.
    assert!(
        bridge
            .lock_state()
            .service_calls
            .iter()
            .any(|(d, m, _)| *d == ServiceDomain::Power && m == "capabilities"),
        "kylver.power init must query shell.power.capabilities()"
    );

    let panel = mgr
        .render_panel("kylver.power", &default_panel_ctx())
        .expect("kylver.power must render panel ViewNode");

    // Verify "Session" section header exists.
    let header =
        find_node_by_key(&panel, "power_session_header").expect("Session section header present");
    assert!(
        matches!(header, ViewNode::SectionHeader { title, .. } if title == "Session"),
        "expected SectionHeader titled 'Session', got {header:?}"
    );

    // Verify the Session strip row contains all 5 expected buttons in order.
    let strip = find_node_by_key(&panel, "power_session_strip").expect("session strip row present");
    let children = match strip {
        ViewNode::Row { children, .. } => children,
        other => panic!("expected Row for power_session_strip, got {other:?}"),
    };
    assert_eq!(
        children.len(),
        5,
        "expected 5 session buttons in footer strip"
    );

    let expected = [
        (
            "power_session_lock",
            "󰌾",
            "Lock",
            "lock",
            ButtonVariant::Default,
        ),
        (
            "power_session_suspend",
            "󰤄",
            "Suspend",
            "suspend",
            ButtonVariant::Default,
        ),
        (
            "power_session_logout",
            "󰍃",
            "Log Out",
            "logout",
            ButtonVariant::Default,
        ),
        (
            "power_session_reboot",
            "󰜉",
            "Reboot",
            "reboot",
            ButtonVariant::Default,
        ),
        (
            "power_session_shutdown",
            "󰐥",
            "Shut Down",
            "shutdown",
            ButtonVariant::Danger,
        ),
    ];

    for (node, (key, glyph, tooltip, action, variant)) in children.iter().zip(expected) {
        match node {
            ViewNode::Button {
                props,
                icon,
                variant: actual_variant,
                disabled,
                ..
            } => {
                assert_eq!(props.events.key.as_deref(), Some(key));
                assert_eq!(icon.as_deref(), Some(glyph));
                assert_eq!(props.events.tooltip.as_deref(), Some(tooltip));
                assert_eq!(*actual_variant, variant);
                assert!(!disabled, "button {key} should be enabled");
                let on_press = props
                    .events
                    .on_press
                    .as_ref()
                    .expect("enabled session button must wire on_press");
                assert_eq!(on_press.handler, "session_action");
                assert_eq!(on_press.payload, Some(json!({ "action": action })));
            }
            other => panic!("expected Button for {key}, got {other:?}"),
        }
    }

    // Verify desktop (AC-only, no battery) mode also renders the Session footer strip.
    bridge.lock_state().battery_present = false;
    let _ = mgr.deliver_event("power.changed", Value::Null);
    let desktop_panel = mgr
        .render_panel("kylver.power", &default_panel_ctx())
        .expect("desktop panel must render");
    assert!(
        find_node_by_key(&desktop_panel, "power_session_strip").is_some(),
        "desktop AC-only panel must still render Session footer strip"
    );
}

#[test]
fn kylver_power_capability_gating_disables_unavailable_buttons_and_blocks_dispatch() {
    let bridge = Arc::new(PowerMockBridge::with_capabilities(MockCapabilities {
        can_suspend: false,
        can_reboot: true,
        can_poweroff: false,
    }));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let panel = mgr
        .render_panel("kylver.power", &default_panel_ctx())
        .expect("render capability-gated panel");

    // Lock, Log Out, and Reboot remain enabled.
    for (key, tooltip) in [
        ("power_session_lock", "Lock"),
        ("power_session_logout", "Log Out"),
        ("power_session_reboot", "Reboot"),
    ] {
        let btn = find_node_by_key(&panel, key).expect("enabled button present");
        assert!(
            matches!(
                btn,
                ViewNode::Button { props, disabled: false, .. }
                    if props.events.tooltip.as_deref() == Some(tooltip)
                        && props.events.on_press.is_some()
            ),
            "expected enabled button {key} with tooltip '{tooltip}', got {btn:?}"
        );
    }

    // Suspend and Shut Down are disabled with informative tooltips and no press handler.
    for (key, tooltip) in [
        ("power_session_suspend", "Suspend unavailable"),
        ("power_session_shutdown", "Shut Down unavailable"),
    ] {
        let btn = find_node_by_key(&panel, key).expect("disabled button present");
        assert!(
            matches!(
                btn,
                ViewNode::Button {
                    props,
                    variant: ButtonVariant::Default,
                    disabled: true,
                    ..
                } if props.events.tooltip.as_deref() == Some(tooltip)
                    && props.events.on_press.is_none()
            ),
            "expected disabled button {key} with tooltip '{tooltip}', got {btn:?}"
        );
    }

    // Attempting to dispatch unavailable or invalid session actions must be blocked.
    bridge.clear_records();
    mgr.dispatch_action(
        "kylver.power",
        "session_action",
        json!({ "action": "suspend" }),
    )
    .expect("blocked suspend dispatch must not error");
    mgr.dispatch_action(
        "kylver.power",
        "session_action",
        json!({ "action": "shutdown" }),
    )
    .expect("blocked shutdown dispatch must not error");
    mgr.dispatch_action(
        "kylver.power",
        "session_action",
        json!({ "action": "hibernate" }),
    )
    .expect("invalid session action must be ignored safely");

    {
        let s = bridge.lock_state();
        assert!(
            s.ui_commands.is_empty(),
            "blocked/invalid session_action must not close panel: {:?}",
            s.ui_commands
        );
        assert!(
            s.service_calls.is_empty(),
            "blocked/invalid session_action must not call shell.power.session_action: {:?}",
            s.service_calls
        );
        assert!(
            s.process_calls.is_empty(),
            "no subprocess calls permitted: {:?}",
            s.process_calls
        );
    }

    // Re-opening the panel refreshes capabilities dynamically.
    bridge.lock_state().capabilities.can_suspend = true;
    mgr.dispatch_action("kylver.power", "toggle_panel", json!({ "monitor": "DP-1" }))
        .expect("toggle_panel open");
    let refreshed = mgr
        .render_panel("kylver.power", &default_panel_ctx())
        .expect("render refreshed panel");
    let suspend_btn =
        find_node_by_key(&refreshed, "power_session_suspend").expect("suspend button present");
    assert!(
        matches!(
            suspend_btn,
            ViewNode::Button { props, disabled: false, .. }
                if props.events.tooltip.as_deref() == Some("Suspend")
                    && props.events.on_press.is_some()
        ),
        "opening panel must refresh capabilities and enable Suspend: {suspend_btn:?}"
    );
}

#[test]
fn kylver_power_session_action_closes_panel_and_delegates_without_subprocesses() {
    let bridge = Arc::new(PowerMockBridge::default());
    let mut mgr = load_manager(Arc::clone(&bridge));

    for action in ["lock", "suspend", "logout", "reboot", "shutdown"] {
        bridge.clear_records();

        mgr.dispatch_action(
            "kylver.power",
            "session_action",
            json!({ "action": action }),
        )
        .expect("dispatch session_action");

        let s = bridge.lock_state();
        assert_eq!(
            s.ui_commands,
            vec![UiCommand::ClosePanel {
                panel_id: Some("kylver.power".to_owned()),
            }],
            "session_action '{action}' must close kylver.power popout panel"
        );
        assert_eq!(
            s.service_calls,
            vec![(
                ServiceDomain::Power,
                "session_action".to_owned(),
                json!({ "action": action, "skip_confirm": false }),
            )],
            "session_action '{action}' must delegate to shell.power.session_action(action, false)"
        );
        assert!(
            s.process_calls.is_empty(),
            "session_action '{action}' must invoke zero subprocesses: {:?}",
            s.process_calls
        );
    }
}

#[test]
fn kylver_power_defaults_gracefully_when_capabilities_query_fails() {
    let bridge = Arc::new(PowerMockBridge::with_failing_capabilities());
    let mut mgr = load_manager(Arc::clone(&bridge));

    let panel = mgr
        .render_panel("kylver.power", &default_panel_ctx())
        .expect("panel must still render when capabilities query fails");

    for key in [
        "power_session_lock",
        "power_session_suspend",
        "power_session_logout",
        "power_session_reboot",
        "power_session_shutdown",
    ] {
        let btn = find_node_by_key(&panel, key).expect("session button present");
        assert!(
            matches!(
                btn,
                ViewNode::Button {
                    disabled: false,
                    ..
                }
            ),
            "fallback capabilities should keep {key} enabled when host capabilities() is unavailable"
        );
    }
}

#[test]
fn kylver_power_direct_render_panel_and_toggle_visible_sync_refresh_capabilities() {
    let bridge = Arc::new(PowerMockBridge::with_capabilities(MockCapabilities {
        can_suspend: false,
        can_reboot: false,
        can_poweroff: false,
    }));
    let mut mgr = load_manager(Arc::clone(&bridge));

    // Mutate capabilities on the host and call render_panel directly (without toggle_panel,
    // simulating Tab-cycling or external open_panel).
    bridge.clear_records();
    bridge.lock_state().capabilities = MockCapabilities {
        can_suspend: true,
        can_reboot: true,
        can_poweroff: false,
    };
    let panel = mgr
        .render_panel("kylver.power", &default_panel_ctx())
        .expect("direct render_panel must succeed");

    assert!(
        bridge
            .lock_state()
            .service_calls
            .iter()
            .any(|(d, m, _)| *d == ServiceDomain::Power && m == "capabilities"),
        "direct render_panel must refresh shell.power.capabilities()"
    );
    let suspend_btn =
        find_node_by_key(&panel, "power_session_suspend").expect("suspend button present");
    assert!(
        matches!(
            suspend_btn,
            ViewNode::Button { props, disabled: false, .. }
                if props.events.tooltip.as_deref() == Some("Suspend")
                    && props.events.on_press.is_some()
        ),
        "direct render_panel must reflect refreshed can_suspend=true: {suspend_btn:?}"
    );
    let reboot_btn =
        find_node_by_key(&panel, "power_session_reboot").expect("reboot button present");
    assert!(
        matches!(
            reboot_btn,
            ViewNode::Button { props, disabled: false, .. }
                if props.events.tooltip.as_deref() == Some("Reboot")
                    && props.events.on_press.is_some()
        ),
        "direct render_panel must reflect refreshed can_reboot=true: {reboot_btn:?}"
    );
    let shutdown_btn =
        find_node_by_key(&panel, "power_session_shutdown").expect("shutdown button present");
    assert!(
        matches!(
            shutdown_btn,
            ViewNode::Button { props, disabled: true, .. }
                if props.events.tooltip.as_deref() == Some("Shut Down unavailable")
                    && props.events.on_press.is_none()
        ),
        "direct render_panel must keep can_poweroff=false disabled: {shutdown_btn:?}"
    );

    // Verify toggle_panel syncs panel_open from host's `visible` response even if local
    // `panel_open` was stale (e.g. after backdrop dismiss).
    bridge.lock_state().toggle_panel_visible = Some(true);
    mgr.dispatch_action("kylver.power", "toggle_panel", json!({ "monitor": "DP-1" }))
        .expect("first toggle_panel open");

    // Simulate backdrop dismiss without notifying Luau, then toggle again: host returns
    // `visible: true`, so Luau must treat the panel as open and refresh power + capabilities.
    bridge.clear_records();
    bridge.lock_state().capabilities.can_poweroff = true;
    let ipc_res = mgr
        .on_ipc("kylver.power", "toggle", Vec::new())
        .expect("ipc toggle synced with host visible=true");
    assert_eq!(ipc_res["open"], Value::Bool(true));
    assert!(
        bridge
            .lock_state()
            .service_calls
            .iter()
            .any(|(d, m, _)| *d == ServiceDomain::Power && m == "capabilities"),
        "synced toggle open must refresh capabilities"
    );
    let synced_panel = mgr
        .render_panel("kylver.power", &default_panel_ctx())
        .expect("render synced panel");
    let synced_shutdown =
        find_node_by_key(&synced_panel, "power_session_shutdown").expect("shutdown button");
    assert!(
        matches!(
            synced_shutdown,
            ViewNode::Button { props, disabled: false, .. }
                if props.events.tooltip.as_deref() == Some("Shut Down")
                    && props.events.on_press.is_some()
        ),
        "synced toggle open must expose updated can_poweroff=true: {synced_shutdown:?}"
    );
}
