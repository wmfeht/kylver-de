// SPDX-License-Identifier: MIT

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use kylver_luau::{
    ExtensionManager, HostBridge, HostError, HostResult, MonitorCtx, PanelCtx, ProcessRunOutput,
    ProcessRunRequest, ProcessSpawnRequest, ServiceDomain, UiCommand, ViewNode,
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
        | ViewNode::Text { props, .. }
        | ViewNode::Canvas { props, .. } => props.events.key.as_deref() == Some(target_key),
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

fn assert_no_session_controls(panel: &ViewNode) {
    for key in [
        "power_session_header",
        "power_session_strip",
        "power_session_lock",
        "power_session_suspend",
        "power_session_logout",
        "power_session_reboot",
        "power_session_shutdown",
    ] {
        assert!(
            find_node_by_key(panel, key).is_none(),
            "Power panel must omit {key}"
        );
    }
}

#[path = "ext_kylver_power_tests/charge_limit.rs"]
mod charge_limit;

#[path = "ext_kylver_power_tests/desktop.rs"]
mod desktop;

#[test]
fn kylver_power_panel_omits_session_controls_and_capabilities_queries() {
    let bridge = Arc::new(PowerMockBridge::with_capabilities(MockCapabilities {
        can_suspend: false,
        can_reboot: false,
        can_poweroff: false,
    }));
    let mut mgr = load_manager(Arc::clone(&bridge));
    assert!(
        !bridge
            .lock_state()
            .service_calls
            .iter()
            .any(|(d, m, _)| *d == ServiceDomain::Power && m == "capabilities"),
        "kylver.power init must not query session capabilities"
    );

    let panel = mgr
        .render_panel("kylver.power", &default_panel_ctx())
        .expect("kylver.power must render panel ViewNode");
    assert!(
        matches!(
            find_node_by_key(&panel, "power_panel_title"),
            Some(ViewNode::Text { text, .. }) if text == "Power"
        ),
        "Power panel title must be 'Power'"
    );
    assert_no_session_controls(&panel);

    bridge.clear_records();
    for action in ["lock", "suspend", "logout", "reboot", "shutdown"] {
        mgr.dispatch_action(
            "kylver.power",
            "session_action",
            json!({ "action": action }),
        )
        .expect("removed session_action ignored safely");
    }
    let s = bridge.lock_state();
    assert!(s.ui_commands.is_empty());
    assert!(s.service_calls.is_empty());
    assert!(s.process_calls.is_empty());
}

#[test]
fn kylver_power_history_defaults_collapsed_and_toggles_cleanly() {
    let bridge = Arc::new(PowerMockBridge::with_charge_limit(
        MockChargeLimit::writable(),
    ));
    let mut mgr = load_manager(Arc::clone(&bridge));

    let initial = mgr
        .render_panel("kylver.power", &default_panel_ctx())
        .expect("initial panel");
    assert!(find_node_by_key(&initial, "power_history_toggle").is_some());
    assert!(find_node_by_key(&initial, "power_stats_grid").is_none());
    assert!(find_node_by_key(&initial, "battery_usage_chart").is_none());

    mgr.dispatch_action("kylver.power", "toggle_history", Value::Null)
        .expect("expand history");
    let expanded = mgr
        .render_panel("kylver.power", &default_panel_ctx())
        .expect("expanded panel");
    assert!(find_node_by_key(&expanded, "power_stats_grid").is_some());
    assert!(find_node_by_key(&expanded, "battery_usage_chart").is_some());

    mgr.dispatch_action("kylver.power", "toggle_history", Value::Null)
        .expect("collapse history");
    let collapsed = mgr
        .render_panel("kylver.power", &default_panel_ctx())
        .expect("collapsed panel");
    assert!(find_node_by_key(&collapsed, "power_stats_grid").is_none());
    assert!(find_node_by_key(&collapsed, "battery_usage_chart").is_none());

    mgr.dispatch_action("kylver.power", "toggle_history", Value::Null)
        .expect("expand before close");
    mgr.dispatch_action("kylver.power", "panel_key", json!({ "key": "Escape" }))
        .expect("escape closes and resets disclosure");
    let reopened = mgr
        .render_panel("kylver.power", &default_panel_ctx())
        .expect("reopened panel");
    assert!(find_node_by_key(&reopened, "power_stats_grid").is_none());
    assert!(find_node_by_key(&reopened, "battery_usage_chart").is_none());
}

#[test]
fn kylver_power_works_when_capabilities_query_fails() {
    let bridge = Arc::new(PowerMockBridge::with_failing_capabilities());
    let mut mgr = load_manager(Arc::clone(&bridge));
    let panel = mgr
        .render_panel("kylver.power", &default_panel_ctx())
        .expect("panel must render when capabilities query fails");
    assert_no_session_controls(&panel);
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

    assert!(find_node_by_key(&panel, "charge_limit_toggle").is_none());
    assert!(find_node_by_key(&panel, "charge_limit_presets").is_none());
    assert!(find_node_by_key(&panel, "top_up_once_toggle").is_none());
    assert!(find_node_by_key(&panel, "charging_card").is_none());
    assert_no_session_controls(&panel);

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
fn kylver_power_desktop_without_battery_or_profiles_renders_power_header_and_bar_icon() {
    let bridge = Arc::new(PowerMockBridge::desktop_without_battery_or_profiles());
    let mut mgr = load_manager(Arc::clone(&bridge));

    desktop::assert_horizontal_icon(&mut mgr);
    desktop::assert_vertical_icon(&mut mgr);

    let Some(panel) = mgr.render_panel("kylver.power", &default_panel_ctx()) else {
        panic!("desktop panel without battery or PPD must render");
    };
    assert!(
        matches!(
            find_node_by_key(&panel, "power_panel_title"),
            Some(ViewNode::Text { text, .. }) if text == "Power"
        ),
        "expected Power header title on desktop without PPD"
    );
    assert!(find_node_by_key(&panel, "power_history_disclosure").is_none());
    assert!(find_node_by_key(&panel, "charge_limit_toggle").is_none());
    assert!(find_node_by_key(&panel, "power_profile_picker").is_none());
    assert_no_session_controls(&panel);
}
