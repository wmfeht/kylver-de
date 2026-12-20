// SPDX-License-Identifier: MIT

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

#[path = "ext_kylver_power_tests/mock.rs"]
mod mock;
use mock::{MockCapabilities, MockChargeLimit, PowerMockBridge};

impl PowerMockBridge {
    fn reject_process(&self, call: String) -> HostError {
        self.lock_state().process_calls.push(call);
        HostError::Unsupported("kylver.power must never spawn subprocesses".to_owned())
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
        Err(self.reject_process(format!("run:{}", request.program)))
    }

    fn process_spawn(&self, _ext_id: &str, request: ProcessSpawnRequest) -> HostResult<u32> {
        Err(self.reject_process(format!("spawn:{}", request.program)))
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

        s.power_call(method, &params)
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

#[path = "ext_kylver_power_tests/session.rs"]
mod session;

#[path = "ext_kylver_power_tests/charge_limit.rs"]
mod charge_limit;

#[path = "ext_kylver_power_tests/desktop.rs"]
mod desktop;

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

    session::assert_footer_buttons(children);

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

    session::assert_gated_buttons(&panel);
    session::check_blocked_actions(&mut mgr, &bridge);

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
    session::assert_refreshed_buttons(&panel);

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
    let bridge = Arc::new(PowerMockBridge::with_charge_limit(
        MockChargeLimit::writable(),
    ));
    let mut mgr = load_manager(Arc::clone(&bridge));

    charge_limit::assert_initial_controls(&mut mgr);
    charge_limit::enable_battery_saver(&mut mgr, &bridge);
    charge_limit::select_ninety_percent(&mut mgr, &bridge);
    charge_limit::start_and_cancel_top_up(&mut mgr, &bridge);
    charge_limit::check_hardware_bounds(&mut mgr);
}

#[test]
fn kylver_power_charge_limit_readonly_disables_controls_with_udev_hint_and_blocks_writes() {
    let bridge = Arc::new(PowerMockBridge::with_charge_limit(
        MockChargeLimit::read_only(),
    ));
    let mut mgr = load_manager(Arc::clone(&bridge));

    let Some(panel) = mgr.render_panel("kylver.power", &default_panel_ctx()) else {
        panic!("panel must render for read-only charge limit");
    };

    charge_limit::assert_read_only_controls(&panel);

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
    let bridge = Arc::new(PowerMockBridge::with_charge_limit(
        MockChargeLimit::default(),
    ));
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
    let bridge = Arc::new(PowerMockBridge::with_charge_limit(
        MockChargeLimit::writable(),
    ));
    let err_text =
        "permission denied writing /sys/class/power_supply/BAT0/charge_control_end_threshold";
    bridge.lock_state().charge_limit_error = Some(err_text.to_owned());

    let mut mgr = load_manager(Arc::clone(&bridge));
    charge_limit::check_failed_enable(&mut mgr);
    charge_limit::retry_after_error(&mut mgr, &bridge);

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

    desktop::assert_horizontal_icon(&mut mgr);
    desktop::assert_vertical_icon(&mut mgr);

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
