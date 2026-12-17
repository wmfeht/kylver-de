// SPDX-License-Identifier: MIT

//! Integration tests for the bundled `kylver.indicators` `--!strict` Luau status pills extension.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use kylver_luau::{
    ExtensionCapability, ExtensionKind, ExtensionManager, ExtensionManifest, ExtensionStatus,
    HostBridge, HostResult, ServiceDomain, TimerSpec, ViewNode,
};
use serde_json::{Value, json};

#[path = "ext_kylver_indicators_tests/host.rs"]
mod host;
use host::IndicatorsMockState;

#[path = "ext_kylver_indicators_tests/pills.rs"]
mod pills;
use pills::{
    MicPulse, assert_active_toggles, assert_caps_lock_pill, assert_orientation,
    assert_recording_pill, collect_bar_buttons, find_node_by_key, horizontal_ctx, vertical_ctx,
};

const EXT_ID: &str = "kylver.indicators";
const STAY_AWAKE: &str = "kylver.stay-awake";

#[derive(Default)]
struct IndicatorsMockBridge {
    state: Mutex<IndicatorsMockState>,
}

impl IndicatorsMockBridge {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, IndicatorsMockState> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn clear_calls(&self) {
        let mut s = self.lock_state();
        s.service_calls.clear();
        s.notification_calls.clear();
        s.scheduled_timers.clear();
        s.cancelled_timers.clear();
    }
}

impl HostBridge for IndicatorsMockBridge {
    fn ipc_register(&self, ext_id: &str, target: &str) -> HostResult<()> {
        if matches!(ext_id, EXT_ID | STAY_AWAKE) {
            self.lock_state()
                .registered_ipc_targets
                .push(target.to_owned());
        }
        Ok(())
    }

    fn timer_schedule(&self, ext_id: &str, spec: TimerSpec) -> HostResult<String> {
        Ok(self.lock_state().schedule_timer(ext_id, spec))
    }

    fn timer_cancel(&self, ext_id: &str, timer_id: &str) -> HostResult<bool> {
        if ext_id == EXT_ID {
            let mut s = self.lock_state();
            s.cancelled_timers.push(timer_id.to_owned());
        }
        Ok(true)
    }

    fn service_call(
        &self,
        ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        params: Value,
    ) -> HostResult<Value> {
        let mut s = self.lock_state();
        if matches!(ext_id, EXT_ID | STAY_AWAKE) {
            s.service_calls
                .push((domain, method.to_owned(), params.clone()));
        }
        s.dispatch(domain, method, &params)
    }

    fn notifications_is_dnd(&self, ext_id: &str) -> HostResult<bool> {
        let mut s = self.lock_state();
        if ext_id == EXT_ID {
            s.notification_calls.push("is_dnd".to_owned());
        }
        Ok(s.dnd)
    }

    fn notifications_set_dnd(&self, ext_id: &str, enabled: bool) -> HostResult<bool> {
        let mut s = self.lock_state();
        if ext_id == EXT_ID {
            s.notification_calls.push(format!("set_dnd:{enabled}"));
        }
        s.dnd = enabled;
        Ok(s.dnd)
    }

    fn notifications_toggle_dnd(&self, ext_id: &str) -> HostResult<bool> {
        let mut s = self.lock_state();
        if ext_id == EXT_ID {
            s.notification_calls.push("toggle_dnd".to_owned());
        }
        s.dnd = !s.dnd;
        Ok(s.dnd)
    }
}

fn bundled_extensions_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")
}

fn load_manager(bridge: Arc<IndicatorsMockBridge>) -> ExtensionManager {
    let mut mgr = ExtensionManager::with_dirs(
        bridge as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    );
    let errs = mgr.discover_and_load();
    assert!(
        errs.is_empty(),
        "expected zero discovery/load errors, got: {errs:?}"
    );
    assert_eq!(mgr.extension_status(EXT_ID), Some(&ExtensionStatus::Active));
    mgr
}

#[test]
fn manifest_declares_expected_metadata_defaults_capabilities_and_settings() {
    let bridge = Arc::new(IndicatorsMockBridge::default());
    let mgr = load_manager(Arc::clone(&bridge));

    let Some(manifest) = mgr.extension_manifest(EXT_ID) else {
        panic!("expected manifest for {EXT_ID}");
    };
    assert_eq!(manifest.id, EXT_ID);
    assert_eq!(manifest.entry, "init.luau");
    assert_bar_capabilities(manifest);
    assert_indicator_settings(manifest);
    assert!(!manifest.has_capability(ExtensionCapability::Idle));
    let widget = mgr.extension_manifest(STAY_AWAKE).expect("Stay Awake");
    assert!(widget.has_kind(ExtensionKind::Bar));
    assert!(widget.has_capability(ExtensionCapability::Idle));
    assert!(widget.has_capability(ExtensionCapability::Ipc));
    assert_eq!(widget.capabilities.len(), 2);

    let state = bridge.lock_state();
    for target in [EXT_ID, "idle", "nightlight"] {
        assert!(
            state.registered_ipc_targets.iter().any(|t| t == target),
            "missing IPC target {target}"
        );
    }
    assert!(
        state.scheduled_timers.is_empty(),
        "indicators extension must schedule ZERO timers at idle"
    );
}

fn assert_bar_capabilities(manifest: &ExtensionManifest) {
    assert!(manifest.has_kind(ExtensionKind::Bar));
    assert_eq!(manifest.kinds.len(), 1);

    for cap in [
        ExtensionCapability::Notifications,
        ExtensionCapability::Compositor,
        ExtensionCapability::Capture,
        ExtensionCapability::PipeWire,
        ExtensionCapability::Timer,
        ExtensionCapability::Ipc,
    ] {
        assert!(
            manifest.has_capability(cap),
            "manifest missing required capability {cap}"
        );
    }
    assert!(
        !manifest.has_capability(ExtensionCapability::Process),
        "kylver.indicators must NOT declare process capability"
    );
    assert!(
        !manifest.has_capability(ExtensionCapability::Fs),
        "kylver.indicators must NOT declare fs capability"
    );
}

fn assert_indicator_settings(manifest: &ExtensionManifest) {
    assert_eq!(manifest.defaults.get("section"), Some(&json!("center-end")));
    assert_eq!(manifest.defaults.get("priority"), Some(&json!(0)));
    for key in ["always_show", "hover_reveal"] {
        assert_eq!(manifest.defaults.get(key), Some(&json!(false)), "{key}");
    }
    assert_eq!(
        manifest.defaults.get("items"),
        Some(&json!([
            "screen_recording",
            "caps_lock",
            "night_light",
            "dnd"
        ]))
    );

    let schema_keys: Vec<&str> = manifest
        .settings_schema
        .iter()
        .map(|f| f.key.as_str())
        .collect();
    assert_eq!(schema_keys, vec!["always_show", "hover_reveal", "items"]);
}

#[test]
fn render_bar_returns_none_when_all_indicators_inactive_by_default() {
    let bridge = Arc::new(IndicatorsMockBridge::default());
    let mut mgr = load_manager(Arc::clone(&bridge));

    assert!(
        mgr.render_bar(EXT_ID, &horizontal_ctx()).is_none(),
        "horizontal render_bar must return None (0px) when all indicators are inactive"
    );
    assert!(
        mgr.render_bar(EXT_ID, &vertical_ctx()).is_none(),
        "vertical render_bar must return None (0px) when all indicators are inactive"
    );
    assert!(
        bridge.lock_state().scheduled_timers.is_empty(),
        "idle render_bar must not schedule any timers"
    );
}

#[test]
fn legacy_stay_awake_items_do_not_duplicate_the_standalone_widget() {
    let mut mgr = load_manager(Arc::new(IndicatorsMockBridge::default()));
    let config = json!({ "always_show": true, "items": ["stay_awake", "stayawake", "idle"] });
    mgr.on_config_changed(EXT_ID, config).expect("old config");
    let _ = mgr.deliver_event(
        "idle.changed",
        json!({ "stay_awake": true, "active_inhibitors": 1 }),
    );
    let ctx = horizontal_ctx();
    assert!(mgr.render_bar(EXT_ID, &ctx).is_none());
    let widget = mgr.render_bar(STAY_AWAKE, &ctx).expect("Stay Awake");
    assert!(
        matches!(widget, ViewNode::BarIconButton { active: true, color, .. } if color.as_deref() == Some("accent"))
    );
}

#[test]
fn each_active_indicator_renders_accurate_pill_in_horizontal_and_vertical_orientations() {
    let bridge = Arc::new(IndicatorsMockBridge::default());
    let mut mgr = load_manager(Arc::clone(&bridge));

    activate_all(&mut mgr);
    for (ctx, expect_vertical) in [(horizontal_ctx(), false), (vertical_ctx(), true)] {
        let Some(root) = mgr.render_bar(EXT_ID, &ctx) else {
            panic!("expected ViewNode when all indicators are active");
        };

        assert_orientation(&root, expect_vertical);
        assert_active_toggles(&root);
        assert!(find_node_by_key(&root, "indicator.stay_awake").is_none());
        let Some(ViewNode::BarIconButton {
            glyph,
            active,
            props,
            color,
            ..
        }) = mgr.render_bar(STAY_AWAKE, &ctx)
        else {
            panic!("missing Stay Awake")
        };
        assert_eq!(glyph.as_deref(), Some("\u{ef59}"));
        assert!(active);
        assert_eq!(color.as_deref(), Some("accent"));
        assert_eq!(
            props.events.tooltip.as_deref(),
            Some("Stay Awake: On (Manual)")
        );
        assert!(props.events.on_press.is_some());
        assert_recording_pill(&root);
        assert_caps_lock_pill(&root, expect_vertical);
    }

    // Verify `xkb.caps_lock` fallback also updates Caps Lock state cleanly.
    let _ = mgr.deliver_event(
        "compositor.changed",
        json!({ "xkb": { "caps_lock": false } }),
    );
    let Some(after_xkb_off) = mgr.render_bar(EXT_ID, &horizontal_ctx()) else {
        panic!("expected other pills to remain active");
    };
    assert!(
        find_node_by_key(&after_xkb_off, "indicator.caps_lock").is_none(),
        "xkb.caps_lock=false fallback must clear caps_lock pill"
    );
    let _ = mgr.deliver_event(
        "compositor.changed",
        json!({ "xkb": { "caps_lock": true } }),
    );
    let Some(after_xkb_on) = mgr.render_bar(EXT_ID, &horizontal_ctx()) else {
        panic!("expected pills after xkb.caps_lock=true");
    };
    assert!(
        find_node_by_key(&after_xkb_on, "indicator.caps_lock").is_some(),
        "xkb.caps_lock=true fallback must activate caps_lock pill"
    );
}

fn activate_all(mgr: &mut ExtensionManager) {
    // Activate the standalone widget and all four indicators via reactive host events.
    let _ = mgr.deliver_event("idle.changed", json!({ "stay_awake": true }));
    let _ = mgr.deliver_event("notifications.changed", json!({ "dnd": true }));
    let _ = mgr.deliver_event(
        "compositor.changed",
        json!({
            "night_light": {
                "enabled": true,
                "active": true,
                "mode": "manual",
                "effective_kelvin": 4000,
                "target_night_kelvin": 4000
            },
            "keyboard_locks": {
                "caps_lock": true,
                "num_lock": false
            }
        }),
    );
    let _ = mgr.deliver_event(
        "capture.changed",
        json!({
            "status": {
                "recording": true,
                "audio": "mic",
                "fps": 60,
                "include_cursor": true,
                "elapsed_ms": 1000,
                "frames_written": 60
            }
        }),
    );
}

#[test]
fn click_actions_invoke_exact_host_apis_and_caps_lock_is_non_clickable() {
    let bridge = Arc::new(IndicatorsMockBridge::default());
    {
        let mut s = bridge.lock_state();
        s.recording = true;
        s.caps_lock = true;
    }
    let mut mgr = load_manager(Arc::clone(&bridge));
    bridge.clear_calls();

    mgr.dispatch_action(STAY_AWAKE, "toggle", Value::Null)
        .expect("Stay Awake");
    for id in ["dnd", "night_light", "screen_recording"] {
        if let Err(err) = mgr.dispatch_action(EXT_ID, "indicator_click", json!({ "id": id })) {
            panic!("{id} click failed: {err}");
        }
    }

    let before_caps_calls = bridge.lock_state().service_calls.len();
    let before_caps_notif = bridge.lock_state().notification_calls.len();

    // Caps Lock click -> ignored (clickable = false)
    if let Err(err) = mgr.dispatch_action(EXT_ID, "indicator_click", json!({ "id": "caps_lock" })) {
        panic!("caps_lock click should be a safe no-op: {err}");
    }

    let state = bridge.lock_state();
    assert_service_call(&state, ServiceDomain::Idle, "toggle");
    assert!(
        state.notification_calls.iter().any(|m| m == "toggle_dnd"),
        "expected notifications.toggle_dnd call, got: {:?}",
        state.notification_calls
    );
    assert_service_call(&state, ServiceDomain::Compositor, "toggle_night_light");
    assert_service_call(&state, ServiceDomain::Capture, "record_stop");
    assert_eq!(
        state.service_calls.len(),
        before_caps_calls,
        "caps_lock click must not call any host service"
    );
    assert_eq!(
        state.notification_calls.len(),
        before_caps_notif,
        "caps_lock click must not call notification service"
    );
    assert!(!state.recording);
}

fn assert_service_call(state: &IndicatorsMockState, domain: ServiceDomain, method: &str) {
    assert!(
        state
            .service_calls
            .iter()
            .any(|(d, m, _)| *d == domain && m == method),
        "expected {}.{method} call, got: {:?}",
        domain.as_str(),
        state.service_calls
    );
}

#[test]
fn screen_recording_mic_pulse_dot_scales_with_peak_level_and_respects_reduce_motion() {
    let bridge = Arc::new(IndicatorsMockBridge::default());
    let mut mgr = load_manager(Arc::clone(&bridge));

    let _ = mgr.deliver_event(
        "capture.changed",
        json!({
            "status": { "recording": true }
        }),
    );

    for (normalized, expected_diameter) in [
        (0.0_f64, 8.0_f32),
        (0.5_f64, 13.0_f32),
        (1.0_f64, 18.0_f32),
        (-0.5_f64, 8.0_f32),
        (1.8_f64, 18.0_f32),
    ] {
        let _ = mgr.deliver_event(
            "pipewire.changed",
            json!({
                "mic_peak": {
                    "active": normalized > 0.0,
                    "dbfs": -30.0,
                    "normalized": normalized
                }
            }),
        );

        let pulse = MicPulse {
            normalized,
            expected_diameter,
        };
        pulse.check_default_motion(&mut mgr);
        pulse.check_reduced_motion(&mut mgr);
    }

    // Delivering an unchanged pipewire.changed payload with mic_peak must NOT trigger a
    // redundant synchronous shell.pipewire.peak_level() poll.
    bridge.clear_calls();
    let _ = mgr.deliver_event(
        "pipewire.changed",
        json!({
            "mic_peak": {
                "active": true,
                "dbfs": -30.0,
                "normalized": 1.0
            }
        }),
    );
    assert!(
        !bridge
            .lock_state()
            .service_calls
            .iter()
            .any(|(d, m, _)| *d == ServiceDomain::PipeWire && m == "peak_level"),
        "unchanged pipewire.changed payload carrying mic_peak must not re-poll peak_level"
    );
}

#[test]
fn night_light_avoids_falsely_marking_available_on_monitor_snapshot_false() {
    let bridge = Arc::new(IndicatorsMockBridge::default());
    bridge.lock_state().night_light_available = false;
    let mut mgr = load_manager(Arc::clone(&bridge));

    // MonitorSnapshot with default `night_light_enabled = false` must NOT falsely mark available.
    let _ = mgr.deliver_event(
        "monitor.changed",
        json!({
            "display_backlight": { "available": true, "percent": 70 },
            "kbd_backlight": { "available": false, "percent": 0 },
            "night_light_enabled": false,
            "night_light_kelvin": 4000
        }),
    );

    let Ok(status_before) = mgr.on_ipc("nightlight", "status", Vec::new()) else {
        panic!("nightlight status IPC failed");
    };
    assert_eq!(status_before["available"], json!(false));
    assert_eq!(status_before["active"], json!(false));

    // When `always_show = true`, unavailable night_light must not appear in inactive_block.
    if let Err(err) = mgr.on_config_changed(EXT_ID, json!({ "always_show": true })) {
        panic!("on_config_changed failed: {err}");
    }
    let Some(root_unavail) = mgr.render_bar(EXT_ID, &horizontal_ctx()) else {
        panic!("expected dnd in always_show mode");
    };
    assert!(
        find_node_by_key(&root_unavail, "indicator.night_light").is_none(),
        "unavailable night_light must not falsely render in inactive_block"
    );

    // When MonitorSnapshot reports `night_light_enabled = true`, it becomes available & active.
    let _ = mgr.deliver_event(
        "monitor.changed",
        json!({
            "display_backlight": { "available": true, "percent": 70 },
            "kbd_backlight": { "available": false, "percent": 0 },
            "night_light_enabled": true,
            "night_light_kelvin": 3800
        }),
    );
    let Ok(status_after) = mgr.on_ipc("nightlight", "status", Vec::new()) else {
        panic!("nightlight status IPC after enable failed");
    };
    assert_eq!(status_after["available"], json!(true));
    assert_eq!(status_after["active"], json!(true));
    assert_eq!(status_after["temperature"], json!(3800));

    let Some(root_active) = mgr.render_bar(EXT_ID, &horizontal_ctx()) else {
        panic!("expected active night_light pill");
    };
    let Some(ViewNode::BarIconButton { props, .. }) =
        find_node_by_key(&root_active, "indicator.night_light")
    else {
        panic!("missing indicator.night_light button");
    };
    assert_eq!(props.events.tooltip.as_deref(), Some("Night Light (3800K)"));
}

#[test]
fn always_show_and_hover_reveal_dimmed_toggles_collapse_timer_and_destroy_cancel() {
    let bridge = Arc::new(IndicatorsMockBridge::default());
    let mut mgr = load_manager(Arc::clone(&bridge));
    bridge.clear_calls();

    check_always_show(&mut mgr, &bridge);
    check_hover_debounce(&mut mgr, &bridge);
    check_collapse_and_destroy(&mut mgr, &bridge);
}

fn check_always_show(mgr: &mut ExtensionManager, bridge: &IndicatorsMockBridge) {
    // 1. `always_show = true` renders the 2 revealable inactive toggles at 0.45 opacity,
    //    excludes screen_recording and caps_lock, and schedules ZERO timers.
    if let Err(err) = mgr.on_config_changed(EXT_ID, json!({ "always_show": true })) {
        panic!("enable always_show failed: {err}");
    }
    let Some(always_root) = mgr.render_bar(EXT_ID, &horizontal_ctx()) else {
        panic!("always_show must render inactive_block");
    };
    assert!(find_node_by_key(&always_root, "indicators.active_block").is_none());
    let Some(inactive_block) = find_node_by_key(&always_root, "indicators.inactive_block") else {
        panic!("missing indicators.inactive_block");
    };
    let mut buttons = Vec::new();
    collect_bar_buttons(inactive_block, &mut buttons);
    assert_eq!(
        buttons.len(),
        2,
        "expected exactly 2 revealable toggles (night_light, dnd)"
    );
    for key in ["indicator.night_light", "indicator.dnd"] {
        let Some(ViewNode::BarIconButton {
            opacity, active, ..
        }) = find_node_by_key(inactive_block, key)
        else {
            panic!("missing revealable toggle {key}");
        };
        assert!(!*active);
        assert!(
            matches!(opacity, Some(op) if (*op - 0.45).abs() < 1e-4),
            "expected dimmed opacity 0.45 for {key}, got {opacity:?}"
        );
    }
    assert!(find_node_by_key(&always_root, "indicator.screen_recording").is_none());
    assert!(find_node_by_key(&always_root, "indicator.caps_lock").is_none());
    assert!(bridge.lock_state().scheduled_timers.is_empty());
}

#[track_caller]
fn hover(mgr: &mut ExtensionManager, hovered: bool) {
    if let Err(err) = mgr.dispatch_action(EXT_ID, "hover_change", json!({ "hovered": hovered })) {
        panic!("hover_change({hovered}) failed: {err}");
    }
}

fn check_hover_debounce(mgr: &mut ExtensionManager, bridge: &IndicatorsMockBridge) {
    // 2. Switch to `hover_reveal = true`, `always_show = false`.
    if let Err(err) = mgr.on_config_changed(
        EXT_ID,
        json!({ "always_show": false, "hover_reveal": true }),
    ) {
        panic!("enable hover_reveal failed: {err}");
    }
    assert!(
        mgr.render_bar(EXT_ID, &horizontal_ctx()).is_none(),
        "hover_reveal without active hover or active pills returns None"
    );

    // Hover enter -> reveals inactive toggles at 0.45 opacity.
    hover(mgr, true);
    let Some(hover_root) = mgr.render_bar(EXT_ID, &horizontal_ctx()) else {
        panic!("hover enter must reveal dimmed toggles");
    };
    assert!(find_node_by_key(&hover_root, "indicators.inactive_block").is_some());

    // Hover leave -> schedules 120ms `indicators.collapse` timer; stays revealed until fired.
    hover(mgr, false);
    let first_timer_id = {
        let s = bridge.lock_state();
        assert_eq!(s.scheduled_timers.len(), 1);
        let (tid, spec) = &s.scheduled_timers[0];
        assert_eq!(
            *spec,
            TimerSpec::AfterMs {
                delay_ms: 120,
                topic: "indicators.collapse".to_owned()
            }
        );
        tid.clone()
    };
    assert!(
        mgr.render_bar(EXT_ID, &horizontal_ctx()).is_some(),
        "inactive_block must stay revealed during 120ms debounce window"
    );

    // Re-enter hover before timer fires -> cancels first timer; stale event is ignored by gen guard.
    hover(mgr, true);
    assert!(
        bridge
            .lock_state()
            .cancelled_timers
            .contains(&first_timer_id),
        "re-entering hover must cancel pending collapse timer"
    );
    let _ = mgr.deliver_event(
        "indicators.collapse",
        json!({ "timer_id": first_timer_id, "topic": "indicators.collapse" }),
    );
    assert!(
        mgr.render_bar(EXT_ID, &horizontal_ctx()).is_some(),
        "stale collapse timer must not collapse after hover re-entered"
    );
}

fn check_collapse_and_destroy(mgr: &mut ExtensionManager, bridge: &IndicatorsMockBridge) {
    // Leave hover again -> schedules second 120ms timer; firing it collapses back to None.
    hover(mgr, false);
    let second_timer_id = {
        let s = bridge.lock_state();
        assert_eq!(s.scheduled_timers.len(), 2);
        s.scheduled_timers[1].0.clone()
    };
    let _ = mgr.deliver_event(
        "indicators.collapse",
        json!({ "timer_id": second_timer_id, "topic": "indicators.collapse" }),
    );
    assert!(
        mgr.render_bar(EXT_ID, &horizontal_ctx()).is_none(),
        "firing active collapse timer must collapse back to None"
    );

    // Hover enter + hover leave schedules a third timer, then destroy cancels it cleanly.
    hover(mgr, true);
    hover(mgr, false);
    let third_timer_id = {
        let s = bridge.lock_state();
        assert_eq!(s.scheduled_timers.len(), 3);
        s.scheduled_timers[2].0.clone()
    };
    if let Err(err) = mgr.set_enabled(EXT_ID, false) {
        panic!("disabling extension (destroy) failed: {err}");
    }
    assert!(
        bridge
            .lock_state()
            .cancelled_timers
            .contains(&third_timer_id),
        "destroy() must cancel any pending collapse timer"
    );
}

#[test]
fn ipc_targets_indicators_idle_and_nightlight_support_all_actions() {
    let bridge = Arc::new(IndicatorsMockBridge::default());
    let mut mgr = load_manager(Arc::clone(&bridge));

    check_idle_ipc(&mut mgr, &bridge);
    check_nightlight_ipc(&mut mgr);
    check_indicators_ipc(&mut mgr, &bridge);
}

fn check_idle_ipc(mgr: &mut ExtensionManager, bridge: &IndicatorsMockBridge) {
    let Ok(res) = mgr.on_ipc("idle", "status", Vec::new()) else {
        panic!("idle status failed");
    };
    assert_eq!(res["inhibited"], json!(false));

    let Ok(res) = mgr.on_ipc("idle", "on", Vec::new()) else {
        panic!("idle on failed");
    };
    assert_eq!(res["inhibited"], json!(true));
    assert!(bridge.lock_state().idle_inhibited);

    let Ok(res) = mgr.on_ipc("idle", "toggle", Vec::new()) else {
        panic!("idle toggle failed");
    };
    assert_eq!(res["inhibited"], json!(false));
    assert!(!bridge.lock_state().idle_inhibited);

    let Ok(res) = mgr.on_ipc("idle", "on", Vec::new()) else {
        panic!("idle on 2 failed");
    };
    assert_eq!(res["inhibited"], json!(true));
    let Ok(res) = mgr.on_ipc("idle", "off", Vec::new()) else {
        panic!("idle off failed");
    };
    assert_eq!(res["inhibited"], json!(false));

    bridge.lock_state().idle_inhibited = true;
    let Ok(res) = mgr.on_ipc("idle", "refresh", Vec::new()) else {
        panic!("idle refresh failed");
    };
    assert_eq!(res["inhibited"], json!(true));
}

fn check_nightlight_ipc(mgr: &mut ExtensionManager) {
    let Ok(res) = mgr.on_ipc("nightlight", "on", vec![json!(3600)]) else {
        panic!("nightlight on failed");
    };
    assert_eq!(res["active"], json!(true));
    assert_eq!(res["temperature"], json!(3600));

    let Ok(res) = mgr.on_ipc("nightlight", "toggle", Vec::new()) else {
        panic!("nightlight toggle failed");
    };
    assert_eq!(res["active"], json!(false));

    let Ok(res) = mgr.on_ipc("nightlight", "on", Vec::new()) else {
        panic!("nightlight on default failed");
    };
    assert_eq!(res["active"], json!(true));

    let Ok(res) = mgr.on_ipc("nightlight", "off", Vec::new()) else {
        panic!("nightlight off failed");
    };
    assert_eq!(res["active"], json!(false));
}

fn check_indicators_ipc(mgr: &mut ExtensionManager, bridge: &IndicatorsMockBridge) {
    let Ok(res) = mgr.on_ipc(EXT_ID, "toggle", vec![json!("dnd")]) else {
        panic!("indicators toggle dnd failed");
    };
    assert_eq!(res["dnd"], json!(true));
    assert!(bridge.lock_state().dnd);

    let Ok(res) = mgr.on_ipc(EXT_ID, "dnd", vec![json!("off")]) else {
        panic!("indicators dnd off failed");
    };
    assert_eq!(res["dnd"], json!(false));
    assert!(!bridge.lock_state().dnd);

    let Ok(res) = mgr.on_ipc(EXT_ID, "on", vec![json!("night_light"), json!(3800)]) else {
        panic!("indicators on night_light failed");
    };
    assert_eq!(res["active"], json!(true));
    assert_eq!(res["temperature"], json!(3800));

    let Ok(summary) = mgr.on_ipc(EXT_ID, "status", Vec::new()) else {
        panic!("indicators status failed");
    };
    assert_eq!(summary["ok"], json!(true));
    let indicators = &summary["indicators"];
    assert!(indicators.get("stay_awake").is_none());
    assert_eq!(indicators["night_light"], json!(true));
    assert_eq!(indicators["dnd"], json!(false));

    let Ok(refreshed) = mgr.on_ipc(EXT_ID, "refresh", Vec::new()) else {
        panic!("indicators refresh failed");
    };
    assert_eq!(refreshed["ok"], json!(true));

    let Ok(caps_err) = mgr.on_ipc(EXT_ID, "toggle", vec![json!("caps_lock")]) else {
        panic!("indicators toggle caps_lock should return structured error JSON");
    };
    assert_eq!(caps_err["ok"], json!(false));

    let Ok(unknown_err) = mgr.on_ipc(EXT_ID, "nonexistent_cmd", Vec::new()) else {
        panic!("unknown action should return structured error JSON");
    };
    assert_eq!(unknown_err["ok"], json!(false));
}

#[test]
fn nightlight_on_ipc_applies_host_returned_mode_and_temperature() {
    let bridge = Arc::new(IndicatorsMockBridge::default());
    {
        let mut s = bridge.lock_state();
        s.night_light_set_mode_override = Some("schedule".to_owned());
        s.night_light_set_kelvin_override = Some(3400);
    }
    let mut mgr = load_manager(Arc::clone(&bridge));

    // With explicit kelvin argument (uses typed NightLightPatch branch).
    let Ok(res_with_k) = mgr.on_ipc("nightlight", "on", vec![json!(3900)]) else {
        panic!("nightlight on with kelvin failed");
    };
    assert_host_nightlight(&res_with_k, "schedule", 3400);

    // Turn off, then turn on without kelvin argument (uses boolean branch).
    let Ok(_) = mgr.on_ipc("nightlight", "off", Vec::new()) else {
        panic!("nightlight off failed");
    };
    {
        let mut s = bridge.lock_state();
        s.night_light_set_mode_override = Some("auto-solar".to_owned());
        s.night_light_set_kelvin_override = Some(3200);
    }
    let Ok(res_no_k) = mgr.on_ipc("nightlight", "on", Vec::new()) else {
        panic!("nightlight on without kelvin failed");
    };
    assert_host_nightlight(&res_no_k, "auto-solar", 3200);
}

fn assert_host_nightlight(reply: &Value, mode: &str, kelvin: u32) {
    assert_eq!(reply["active"], json!(true));
    assert_eq!(reply["mode"], json!(mode));
    for key in ["temperature", "effective_kelvin"] {
        assert_eq!(reply[key], json!(kelvin), "{key}");
    }
}

#[test]
fn screen_recording_overlay_actions_pass_video_mode_and_wire_secondary_press() {
    let bridge = Arc::new(IndicatorsMockBridge::default());
    let mut mgr = load_manager(Arc::clone(&bridge));
    bridge.clear_calls();

    // 1. Inactive click -> open_overlay({ mode = "video" })
    if let Err(err) = mgr.dispatch_action(
        EXT_ID,
        "indicator_click",
        json!({ "id": "screen_recording" }),
    ) {
        panic!("inactive screen_recording click failed: {err}");
    }
    // 2. Secondary click -> open_overlay({ mode = "video" })
    if let Err(err) = mgr.dispatch_action(
        EXT_ID,
        "indicator_secondary_click",
        json!({ "id": "screen_recording" }),
    ) {
        panic!("screen_recording secondary click failed: {err}");
    }
    // 3. IPC `on` -> open_overlay({ mode = "video" })
    let Ok(ipc_res) = mgr.on_ipc(EXT_ID, "on", vec![json!("screen_recording")]) else {
        panic!("screen_recording IPC on failed");
    };
    assert_eq!(ipc_res["ok"], json!(true));

    let overlay_calls: Vec<Value> = bridge
        .lock_state()
        .service_calls
        .iter()
        .filter(|(d, m, _)| *d == ServiceDomain::Capture && m == "open_overlay")
        .map(|(_, _, p)| p.clone())
        .collect();
    assert_eq!(
        overlay_calls,
        vec![
            json!({ "mode": "video" }),
            json!({ "mode": "video" }),
            json!({ "mode": "video" }),
        ],
        "all three open_overlay call sites must pass mode=\"video\""
    );

    // Active recording button must wire on_secondary_press for right-click overlay access.
    let _ = mgr.deliver_event(
        "capture.changed",
        json!({ "status": { "recording": true } }),
    );
    let Some(root) = mgr.render_bar(EXT_ID, &horizontal_ctx()) else {
        panic!("expected active recording bar node");
    };
    let Some(ViewNode::BarIconButton { props, .. }) =
        find_node_by_key(&root, "indicator.screen_recording.btn")
    else {
        panic!("missing indicator.screen_recording.btn");
    };
    assert!(
        props.events.on_secondary_press.is_some(),
        "recording bar button must bind on_secondary_press"
    );
}

#[test]
fn always_show_true_to_false_does_not_leave_hover_revealed_stuck_true() {
    let bridge = Arc::new(IndicatorsMockBridge::default());
    let mut mgr = load_manager(Arc::clone(&bridge));

    // Enable BOTH always_show and hover_reveal.
    if let Err(err) =
        mgr.on_config_changed(EXT_ID, json!({ "always_show": true, "hover_reveal": true }))
    {
        panic!("config always_show+hover_reveal failed: {err}");
    }
    // Hover enter then hover leave while always_show is true.
    hover(&mut mgr, true);
    hover(&mut mgr, false);
    // Now disable always_show while keeping hover_reveal=true -> must NOT stay stuck revealed!
    if let Err(err) = mgr.on_config_changed(
        EXT_ID,
        json!({ "always_show": false, "hover_reveal": true }),
    ) {
        panic!("config always_show=false failed: {err}");
    }
    assert!(
        mgr.render_bar(EXT_ID, &horizontal_ctx()).is_none(),
        "disabling always_show while unhovered must collapse back to None immediately"
    );

    // Also test flipping always_show true -> false while unhovered after a hover-leave
    // had already started a collapse timer earlier.
    hover(&mut mgr, true);
    hover(&mut mgr, false);
    if let Err(err) =
        mgr.on_config_changed(EXT_ID, json!({ "always_show": true, "hover_reveal": true }))
    {
        panic!("re-enable always_show failed: {err}");
    }
    if let Err(err) = mgr.on_config_changed(
        EXT_ID,
        json!({ "always_show": false, "hover_reveal": true }),
    ) {
        panic!("disable always_show again failed: {err}");
    }
    assert!(
        mgr.render_bar(EXT_ID, &horizontal_ctx()).is_none(),
        "switching always_show true -> false while unhovered must reset state.revealed"
    );
}
