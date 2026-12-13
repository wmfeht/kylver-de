//! Integration tests for the bundled `kylver.power` `--!strict` Luau extension:
//! - Session footer strip, capability gating, and unified session confirmation delegation (`WP-07-7`)
//! - Hardware-gated Charge Limit controls, read-only udev hint, inline error banner, and desktop
//!   bar visibility without battery/PPD (`WP-08-16`)

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use kylver_luau::{
    ButtonVariant, ExtensionManager, HostBridge, HostError, HostResult, MonitorCtx, PanelCtx,
    ProcessRunOutput, ProcessRunRequest, ProcessSpawnRequest, ServiceDomain, UiCommand, ViewNode,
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

#[derive(Clone, Debug)]
struct MockChargeLimit {
    supported: bool,
    writable: bool,
    enabled: bool,
    percent: u8,
    min_percent: u8,
    max_percent: u8,
    top_up_active: bool,
    device: Option<String>,
}

impl Default for MockChargeLimit {
    fn default() -> Self {
        Self {
            supported: false,
            writable: false,
            enabled: false,
            percent: 80,
            min_percent: 50,
            max_percent: 95,
            top_up_active: false,
            device: None,
        }
    }
}

impl MockChargeLimit {
    fn to_json(&self) -> Value {
        json!({
            "supported": self.supported,
            "writable": self.writable,
            "enabled": self.enabled,
            "percent": self.percent,
            "min_percent": self.min_percent,
            "max_percent": self.max_percent,
            "top_up_active": self.top_up_active,
            "device": self.device,
        })
    }
}

struct PowerMockState {
    battery_present: bool,
    profiles_available: bool,
    active_profile: String,
    profiles: Vec<String>,
    charge_limit: Option<MockChargeLimit>,
    charge_limit_error: Option<String>,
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
            profiles_available: true,
            active_profile: "balanced".to_owned(),
            profiles: vec![
                "power-saver".to_owned(),
                "balanced".to_owned(),
                "performance".to_owned(),
            ],
            charge_limit: None,
            charge_limit_error: None,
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

    fn with_charge_limit(charge_limit: MockChargeLimit) -> Self {
        Self {
            state: Mutex::new(PowerMockState {
                charge_limit: Some(charge_limit),
                ..PowerMockState::default()
            }),
        }
    }

    fn desktop_without_battery_or_profiles() -> Self {
        Self {
            state: Mutex::new(PowerMockState {
                battery_present: false,
                profiles_available: false,
                active_profile: String::new(),
                profiles: Vec::new(),
                charge_limit: Some(MockChargeLimit::default()),
                ..PowerMockState::default()
            }),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, PowerMockState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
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
            "state" => {
                let mut payload = json!({
                    "available": s.battery_present || s.profiles_available,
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
                        "available": s.profiles_available,
                        "active_profile": s.active_profile,
                        "profiles": s.profiles
                    },
                    "usage_24h": [],
                });
                if let Some(obj) = payload.as_object_mut() {
                    if let Some(cl) = &s.charge_limit {
                        obj.insert("charge_limit".to_owned(), cl.to_json());
                        obj.insert(
                            "charge_limit_supported".to_owned(),
                            Value::Bool(cl.supported),
                        );
                        obj.insert("charge_limit_enabled".to_owned(), Value::Bool(cl.enabled));
                        obj.insert("charge_limit_percent".to_owned(), json!(cl.percent));
                        obj.insert("top_up_active".to_owned(), Value::Bool(cl.top_up_active));
                    } else {
                        obj.insert("charge_limit_enabled".to_owned(), Value::Bool(false));
                        obj.insert("charge_limit_percent".to_owned(), json!(80));
                    }
                }
                Ok(payload)
            }
            "profiles" => Ok(json!(s.profiles)),
            "active_profile" => Ok(Value::String(s.active_profile.clone())),
            "set_charge_limit" => {
                if let Some(err_msg) = &s.charge_limit_error {
                    return Err(HostError::OperationFailed(err_msg.clone()));
                }
                if let Some(cl) = s.charge_limit.as_mut() {
                    if let Some(arr) = params.as_array() {
                        if let Some(enabled) = arr.first().and_then(Value::as_bool) {
                            cl.enabled = enabled;
                            if !enabled {
                                cl.top_up_active = false;
                            }
                        }
                        if let Some(pct) = arr
                            .get(1)
                            .and_then(Value::as_u64)
                            .and_then(|v| u8::try_from(v).ok())
                        {
                            cl.percent = pct.clamp(cl.min_percent, cl.max_percent);
                        }
                    } else if let Some(obj) = params.as_object() {
                        if let Some(enabled) = obj.get("enabled").and_then(Value::as_bool) {
                            cl.enabled = enabled;
                            if !enabled {
                                cl.top_up_active = false;
                            }
                        }
                        if let Some(pct) = obj
                            .get("percent")
                            .and_then(Value::as_u64)
                            .and_then(|v| u8::try_from(v).ok())
                        {
                            cl.percent = pct.clamp(cl.min_percent, cl.max_percent);
                        }
                    }
                    let limit_json = cl.to_json();
                    return Ok(json!({
                        "ok": true,
                        "charge_limit": limit_json,
                        "supported": cl.supported,
                        "writable": cl.writable,
                        "enabled": cl.enabled,
                        "percent": cl.percent,
                        "top_up_active": cl.top_up_active,
                        "device": cl.device,
                    }));
                }
                Ok(json!({ "ok": true }))
            }
            "top_up_once" => {
                if let Some(err_msg) = &s.charge_limit_error {
                    return Err(HostError::OperationFailed(err_msg.clone()));
                }
                if let Some(cl) = s.charge_limit.as_mut() {
                    cl.top_up_active = true;
                    let limit_json = cl.to_json();
                    return Ok(json!({
                        "ok": true,
                        "charge_limit": limit_json,
                        "supported": cl.supported,
                        "writable": cl.writable,
                        "enabled": cl.enabled,
                        "percent": cl.percent,
                        "top_up_active": cl.top_up_active,
                        "device": cl.device,
                    }));
                }
                Ok(json!({ "ok": true }))
            }
            "cancel_top_up" => {
                if let Some(err_msg) = &s.charge_limit_error {
                    return Err(HostError::OperationFailed(err_msg.clone()));
                }
                if let Some(cl) = s.charge_limit.as_mut() {
                    cl.top_up_active = false;
                    let limit_json = cl.to_json();
                    return Ok(json!({
                        "ok": true,
                        "charge_limit": limit_json,
                        "supported": cl.supported,
                        "writable": cl.writable,
                        "enabled": cl.enabled,
                        "percent": cl.percent,
                        "top_up_active": cl.top_up_active,
                        "device": cl.device,
                    }));
                }
                Ok(json!({ "ok": true }))
            }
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
        | ViewNode::Toggle { props, .. }
        | ViewNode::Segmented { props, .. }
        | ViewNode::BarIconButton { props, .. }
        | ViewNode::PanelHero { props, .. }
        | ViewNode::Progress { props, .. }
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

#[test]
fn kylver_power_charge_limit_supported_and_writable_renders_controls_and_dispatches_calls() {
    let bridge = Arc::new(PowerMockBridge::with_charge_limit(MockChargeLimit {
        supported: true,
        writable: true,
        enabled: false,
        percent: 80,
        min_percent: 50,
        max_percent: 95,
        top_up_active: false,
        device: Some("BAT0".to_owned()),
    }));
    let mut mgr = load_manager(Arc::clone(&bridge));

    let Some(initial_panel) = mgr.render_panel("kylver.power", &default_panel_ctx()) else {
        panic!("kylver.power must render panel when charge_limit is supported");
    };

    let Some(saver_toggle) = find_node_by_key(&initial_panel, "charge_limit_toggle") else {
        panic!("charge_limit_toggle must render when charge_limit.supported == true");
    };
    assert!(
        matches!(
            saver_toggle,
            ViewNode::Toggle {
                label,
                checked: false,
                disabled: false,
                on_change: Some(action),
                ..
            } if label == "Battery Saver (80% limit)" && action.handler == "toggle_charge_limit"
        ),
        "expected enabled Battery Saver toggle at 80%, got {saver_toggle:?}"
    );
    assert!(
        find_node_by_key(&initial_panel, "charge_limit_presets").is_none(),
        "threshold preset pills should be hidden while charge_limit_enabled == false"
    );
    let Some(top_up_initial) = find_node_by_key(&initial_panel, "top_up_once_toggle") else {
        panic!("top_up_once_toggle must render when charge_limit.supported == true");
    };
    assert!(
        matches!(
            top_up_initial,
            ViewNode::Toggle {
                label,
                checked: false,
                disabled: true,
                ..
            } if label == "Top up to 100% once"
        ),
        "expected disabled Top up to 100% once toggle while Battery Saver is off, got {top_up_initial:?}"
    );

    // Enable Battery Saver -> calls shell.power.set_charge_limit(true, 80).
    bridge.clear_records();
    if let Err(err) = mgr.dispatch_action(
        "kylver.power",
        "toggle_charge_limit",
        json!({ "checked": true }),
    ) {
        panic!("toggle_charge_limit(true) failed: {err:?}");
    }
    assert_eq!(
        bridge.lock_state().service_calls,
        vec![(
            ServiceDomain::Power,
            "set_charge_limit".to_owned(),
            json!([true, 80]),
        )],
        "enabling Battery Saver must invoke shell.power.set_charge_limit(true, 80)"
    );

    let Some(enabled_panel) = mgr.render_panel("kylver.power", &default_panel_ctx()) else {
        panic!("panel must render after enabling charge limit");
    };
    let Some(presets_node) = find_node_by_key(&enabled_panel, "charge_limit_presets") else {
        panic!(
            "charge_limit_presets segmented picker must render when charge_limit_enabled == true"
        );
    };
    match presets_node {
        ViewNode::Segmented {
            selected,
            options,
            disabled,
            on_change,
            ..
        } => {
            assert_eq!(selected.as_deref(), Some("80"));
            assert!(!disabled, "presets must be enabled when writable == true");
            assert_eq!(
                on_change.as_ref().map(|a| a.handler.as_str()),
                Some("set_charge_limit_percent")
            );
            let pairs: Vec<(&str, &str)> = options
                .iter()
                .map(|o| (o.value.as_str(), o.label.as_str()))
                .collect();
            assert_eq!(pairs, vec![("60", "60%"), ("80", "80%"), ("90", "90%")]);
        }
        other => panic!("expected Segmented node for charge_limit_presets, got {other:?}"),
    }

    // Select 90% preset pill -> calls shell.power.set_charge_limit(true, 90).
    bridge.clear_records();
    if let Err(err) = mgr.dispatch_action(
        "kylver.power",
        "set_charge_limit_percent",
        json!({ "value": "90" }),
    ) {
        panic!("set_charge_limit_percent(90) failed: {err:?}");
    }
    assert_eq!(
        bridge.lock_state().service_calls,
        vec![(
            ServiceDomain::Power,
            "set_charge_limit".to_owned(),
            json!([true, 90]),
        )],
        "selecting 90% preset must invoke shell.power.set_charge_limit(true, 90)"
    );

    let Some(panel_90) = mgr.render_panel("kylver.power", &default_panel_ctx()) else {
        panic!("panel must render after setting 90% threshold");
    };
    let Some(saver_90) = find_node_by_key(&panel_90, "charge_limit_toggle") else {
        panic!("charge_limit_toggle must be present");
    };
    assert!(
        matches!(
            saver_90,
            ViewNode::Toggle { label, checked: true, .. } if label == "Battery Saver (90% limit)"
        ),
        "expected Battery Saver (90% limit) label after preset update, got {saver_90:?}"
    );

    // Turning ON "Top up to 100% once" calls shell.power.top_up_once().
    bridge.clear_records();
    if let Err(err) = mgr.dispatch_action("kylver.power", "top_up_once", json!({ "checked": true }))
    {
        panic!("top_up_once(true) failed: {err:?}");
    }
    assert_eq!(
        bridge.lock_state().service_calls,
        vec![(ServiceDomain::Power, "top_up_once".to_owned(), Value::Null)],
        "enabling top_up_once must call shell.power.top_up_once()"
    );
    let Some(panel_top_up) = mgr.render_panel("kylver.power", &default_panel_ctx()) else {
        panic!("panel must render after top_up_once(true)");
    };
    let Some(top_up_active_node) = find_node_by_key(&panel_top_up, "top_up_once_toggle") else {
        panic!("top_up_once_toggle must be present");
    };
    assert!(
        matches!(
            top_up_active_node,
            ViewNode::Toggle {
                checked: true,
                disabled: false,
                ..
            }
        ),
        "expected checked top_up_once_toggle after top_up_once(), got {top_up_active_node:?}"
    );

    // Turning OFF "Top up to 100% once" calls shell.power.cancel_top_up().
    bridge.clear_records();
    if let Err(err) =
        mgr.dispatch_action("kylver.power", "top_up_once", json!({ "checked": false }))
    {
        panic!("top_up_once(false) failed: {err:?}");
    }
    assert_eq!(
        bridge.lock_state().service_calls,
        vec![(
            ServiceDomain::Power,
            "cancel_top_up".to_owned(),
            Value::Null
        )],
        "disabling top_up_once must call shell.power.cancel_top_up()"
    );
    let Some(panel_canceled) = mgr.render_panel("kylver.power", &default_panel_ctx()) else {
        panic!("panel must render after cancel_top_up");
    };
    let Some(top_up_canceled_node) = find_node_by_key(&panel_canceled, "top_up_once_toggle") else {
        panic!("top_up_once_toggle must be present");
    };
    assert!(
        matches!(
            top_up_canceled_node,
            ViewNode::Toggle {
                checked: false,
                disabled: false,
                ..
            }
        ),
        "expected unchecked top_up_once_toggle after cancel_top_up(), got {top_up_canceled_node:?}"
    );

    // Preset pills clamp to hardware min_percent..=max_percent bounds.
    let _ = mgr.deliver_event(
        "power.changed",
        json!({
            "charge_limit": {
                "supported": true,
                "writable": true,
                "enabled": true,
                "percent": 80,
                "min_percent": 70,
                "max_percent": 85,
                "top_up_active": false,
                "device": "BAT0"
            }
        }),
    );
    let Some(clamped_panel) = mgr.render_panel("kylver.power", &default_panel_ctx()) else {
        panic!("panel must render with clamped presets");
    };
    let Some(clamped_presets) = find_node_by_key(&clamped_panel, "charge_limit_presets") else {
        panic!("charge_limit_presets must be present");
    };
    match clamped_presets {
        ViewNode::Segmented { options, .. } => {
            let labels: Vec<&str> = options.iter().map(|o| o.label.as_str()).collect();
            assert_eq!(labels, vec!["70%", "80%", "85%"]);
        }
        other => panic!("expected Segmented node for clamped presets, got {other:?}"),
    }
}

#[test]
fn kylver_power_charge_limit_readonly_disables_controls_with_udev_hint_and_blocks_writes() {
    let bridge = Arc::new(PowerMockBridge::with_charge_limit(MockChargeLimit {
        supported: true,
        writable: false,
        enabled: true,
        percent: 80,
        min_percent: 50,
        max_percent: 95,
        top_up_active: false,
        device: Some("BAT0".to_owned()),
    }));
    let mut mgr = load_manager(Arc::clone(&bridge));

    let Some(panel) = mgr.render_panel("kylver.power", &default_panel_ctx()) else {
        panic!("panel must render for read-only charge limit");
    };

    let expected_hint = "Hardware supports charge limit; configure udev permissions to edit";
    let Some(saver_toggle) = find_node_by_key(&panel, "charge_limit_toggle") else {
        panic!("charge_limit_toggle must render when supported == true");
    };
    assert!(
        matches!(
            saver_toggle,
            ViewNode::Toggle {
                checked: true,
                disabled: true,
                description: Some(desc),
                on_change: None,
                ..
            } if desc == expected_hint
        ),
        "read-only charge_limit_toggle must be disabled with udev hint, got {saver_toggle:?}"
    );

    let Some(presets) = find_node_by_key(&panel, "charge_limit_presets") else {
        panic!("charge_limit_presets must render when enabled == true");
    };
    assert!(
        matches!(
            presets,
            ViewNode::Segmented {
                disabled: true,
                on_change: None,
                ..
            }
        ),
        "read-only charge_limit_presets must be disabled with no on_change, got {presets:?}"
    );

    let Some(top_up_toggle) = find_node_by_key(&panel, "top_up_once_toggle") else {
        panic!("top_up_once_toggle must render when supported == true");
    };
    assert!(
        matches!(
            top_up_toggle,
            ViewNode::Toggle {
                disabled: true,
                description: Some(desc),
                on_change: None,
                ..
            } if desc == expected_hint
        ),
        "read-only top_up_once_toggle must be disabled with udev hint, got {top_up_toggle:?}"
    );

    // Direct action & IPC write attempts must be blocked without invoking sysfs write calls.
    bridge.clear_records();
    if let Err(err) = mgr.dispatch_action(
        "kylver.power",
        "toggle_charge_limit",
        json!({ "checked": false }),
    ) {
        panic!("blocked toggle_charge_limit must not error: {err:?}");
    }
    if let Err(err) = mgr.dispatch_action(
        "kylver.power",
        "set_charge_limit_percent",
        json!({ "value": "60" }),
    ) {
        panic!("blocked set_charge_limit_percent must not error: {err:?}");
    }
    if let Err(err) = mgr.dispatch_action("kylver.power", "top_up_once", json!({ "checked": true }))
    {
        panic!("blocked top_up_once(true) must not error: {err:?}");
    }
    if let Err(err) =
        mgr.dispatch_action("kylver.power", "top_up_once", json!({ "checked": false }))
    {
        panic!("blocked top_up_once(false) must not error: {err:?}");
    }
    let ipc_res = match mgr.on_ipc(
        "kylver.power",
        "charge_limit",
        vec![json!(false), json!(80)],
    ) {
        Ok(val) => val,
        Err(err) => panic!("read-only ipc charge_limit must return structured error: {err:?}"),
    };
    assert_eq!(ipc_res["ok"], Value::Bool(false));

    assert!(
        bridge.lock_state().service_calls.is_empty(),
        "read-only charge limit must never fire write calls: {:?}",
        bridge.lock_state().service_calls
    );
}

#[test]
fn kylver_power_charge_limit_unsupported_omits_controls_completely() {
    let bridge = Arc::new(PowerMockBridge::with_charge_limit(MockChargeLimit {
        supported: false,
        writable: false,
        enabled: false,
        percent: 80,
        min_percent: 50,
        max_percent: 95,
        top_up_active: false,
        device: None,
    }));
    let mut mgr = load_manager(Arc::clone(&bridge));

    let Some(panel) = mgr.render_panel("kylver.power", &default_panel_ctx()) else {
        panic!("panel must render when charge_limit.supported == false");
    };

    assert!(
        find_node_by_key(&panel, "charge_limit_toggle").is_none(),
        "charge_limit_toggle must be omitted when charge_limit.supported == false"
    );
    assert!(
        find_node_by_key(&panel, "charge_limit_presets").is_none(),
        "charge_limit_presets must be omitted when charge_limit.supported == false"
    );
    assert!(
        find_node_by_key(&panel, "top_up_once_toggle").is_none(),
        "top_up_once_toggle must be omitted when charge_limit.supported == false"
    );
    assert!(
        find_node_by_key(&panel, "power_session_strip").is_some(),
        "Session footer strip must remain present when charge_limit is unsupported"
    );

    // Direct action dispatches must never invoke backend charge-limit writes.
    bridge.clear_records();
    let _ = mgr.dispatch_action(
        "kylver.power",
        "toggle_charge_limit",
        json!({ "checked": true }),
    );
    let _ = mgr.dispatch_action(
        "kylver.power",
        "set_charge_limit_percent",
        json!({ "value": "80" }),
    );
    let _ = mgr.dispatch_action("kylver.power", "top_up_once", json!({ "checked": true }));
    assert!(
        bridge.lock_state().service_calls.is_empty(),
        "unsupported charge limit must not invoke backend write calls: {:?}",
        bridge.lock_state().service_calls
    );
}

#[test]
fn kylver_power_charge_limit_error_surfaces_inline_status_banner_and_clears_on_recovery() {
    let bridge = Arc::new(PowerMockBridge::with_charge_limit(MockChargeLimit {
        supported: true,
        writable: true,
        enabled: false,
        percent: 80,
        min_percent: 50,
        max_percent: 95,
        top_up_active: false,
        device: Some("BAT0".to_owned()),
    }));
    let err_text =
        "permission denied writing /sys/class/power_supply/BAT0/charge_control_end_threshold";
    bridge.lock_state().charge_limit_error = Some(err_text.to_owned());

    let mut mgr = load_manager(Arc::clone(&bridge));
    if let Err(err) = mgr.dispatch_action(
        "kylver.power",
        "toggle_charge_limit",
        json!({ "checked": true }),
    ) {
        panic!("failed set_charge_limit must be caught cleanly by extension: {err:?}");
    }

    let Some(err_panel) = mgr.render_panel("kylver.power", &default_panel_ctx()) else {
        panic!("panel must render after set_charge_limit error");
    };
    assert!(
        find_node_by_key(&err_panel, "power_status_banner").is_some(),
        "inline status error banner must render after set_charge_limit error"
    );
    let Some(status_msg) = find_node_by_key(&err_panel, "power_status_message") else {
        panic!("power_status_message text node must be present inside status banner");
    };
    assert!(
        matches!(status_msg, ViewNode::Text { text, .. } if text.contains("permission denied")),
        "expected status message containing permission error, got {status_msg:?}"
    );
    let Some(saver_after_err) = find_node_by_key(&err_panel, "charge_limit_toggle") else {
        panic!("charge_limit_toggle must still be present");
    };
    assert!(
        matches!(saver_after_err, ViewNode::Toggle { checked: false, .. }),
        "failed toggle_charge_limit must not flip checked state optimistically: {saver_after_err:?}"
    );

    // Next successful operation clears the inline status banner.
    bridge.lock_state().charge_limit_error = None;
    if let Err(err) = mgr.dispatch_action(
        "kylver.power",
        "toggle_charge_limit",
        json!({ "checked": true }),
    ) {
        panic!("retry toggle_charge_limit(true) failed: {err:?}");
    }
    let Some(recovered_panel) = mgr.render_panel("kylver.power", &default_panel_ctx()) else {
        panic!("panel must render after successful recovery");
    };
    assert!(
        find_node_by_key(&recovered_panel, "power_status_banner").is_none(),
        "status banner must clear after next successful charge limit operation"
    );
    let Some(saver_recovered) = find_node_by_key(&recovered_panel, "charge_limit_toggle") else {
        panic!("charge_limit_toggle must be present");
    };
    assert!(
        matches!(saver_recovered, ViewNode::Toggle { checked: true, .. }),
        "successful retry must update charge_limit_toggle to checked=true"
    );

    // Reopening the panel also clears a stale status banner.
    bridge.lock_state().charge_limit_error = Some("sysfs I/O error".to_owned());
    let _ = mgr.dispatch_action("kylver.power", "top_up_once", json!({ "checked": true }));
    let Some(stale_err_panel) = mgr.render_panel("kylver.power", &default_panel_ctx()) else {
        panic!("panel must render with top_up_once error");
    };
    assert!(
        find_node_by_key(&stale_err_panel, "power_status_banner").is_some(),
        "top_up_once error must populate status banner"
    );

    bridge.lock_state().toggle_panel_visible = Some(true);
    let _ = mgr.dispatch_action("kylver.power", "toggle_panel", json!({ "monitor": "DP-1" }));
    let Some(reopened_panel) = mgr.render_panel("kylver.power", &default_panel_ctx()) else {
        panic!("panel must render after reopen");
    };
    assert!(
        find_node_by_key(&reopened_panel, "power_status_banner").is_none(),
        "reopening the panel must clear stale error status banners"
    );
}

#[test]
fn kylver_power_desktop_without_battery_or_profiles_renders_bar_icon_horizontal_and_vertical() {
    let bridge = Arc::new(PowerMockBridge::desktop_without_battery_or_profiles());
    let mut mgr = load_manager(Arc::clone(&bridge));

    let horiz_ctx = MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        vertical: false,
        bar_thickness: 30.0,
        ..MonitorCtx::default()
    };
    let Some(horiz_bar) = mgr.render_bar("kylver.power", &horiz_ctx) else {
        panic!(
            "desktop without battery or power-profiles-daemon must still render horizontal bar icon"
        );
    };
    assert!(
        matches!(
            &horiz_bar,
            ViewNode::BarIconButton {
                props,
                glyph: Some(glyph),
                ..
            } if props.events.key.as_deref() == Some("power_bar_btn")
                && glyph == "󰐥"
                && props.events.tooltip.as_deref() == Some("Power & Session")
                && props
                    .events
                    .on_press
                    .as_ref()
                    .is_some_and(|a| a.handler == "toggle_panel")
        ),
        "expected horizontal desktop power icon button (󰐥), got {horiz_bar:?}"
    );

    let vert_ctx = MonitorCtx {
        monitor_name: "DP-2".to_owned(),
        bar_position: "left".to_owned(),
        vertical: true,
        bar_thickness: 34.0,
        ..MonitorCtx::default()
    };
    let Some(vert_bar) = mgr.render_bar("kylver.power", &vert_ctx) else {
        panic!(
            "desktop without battery or power-profiles-daemon must still render vertical bar icon"
        );
    };
    assert!(
        matches!(
            &vert_bar,
            ViewNode::BarIconButton {
                props,
                glyph: Some(glyph),
                ..
            } if props.events.key.as_deref() == Some("power_bar_btn")
                && glyph == "󰐥"
                && props.events.tooltip.as_deref() == Some("Power & Session")
                && props.style.width == Some(34.0)
                && props
                    .events
                    .on_press
                    .as_ref()
                    .is_some_and(|a| a.handler == "toggle_panel")
        ),
        "expected vertical desktop power icon button (󰐥, width=34), got {vert_bar:?}"
    );

    // Desktop panel without battery or PPD shows Power & Session hero + Session footer,
    // omitting both charge limit controls and power profile picker.
    let Some(panel) = mgr.render_panel("kylver.power", &default_panel_ctx()) else {
        panic!("desktop panel without battery or PPD must render");
    };
    assert!(
        matches!(
            find_node_by_key(&panel, "power_hero"),
            Some(ViewNode::PanelHero {
                icon: Some(icon),
                title,
                ..
            }) if icon == "󰐥" && title == "Power & Session"
        ),
        "expected Power & Session hero on desktop without PPD"
    );
    assert!(
        find_node_by_key(&panel, "charge_limit_toggle").is_none(),
        "desktop without battery must omit charge_limit_toggle"
    );
    assert!(
        find_node_by_key(&panel, "power_profile_picker").is_none(),
        "desktop without PPD must omit power_profile_picker"
    );
    assert!(
        find_node_by_key(&panel, "power_session_strip").is_some(),
        "desktop without battery or PPD must still render Session footer strip"
    );
}
