//! Integration tests for the bundled `kylver.indicators` `--!strict` Luau status pills extension.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use kylver_luau::{
    ExtensionCapability, ExtensionKind, ExtensionManager, ExtensionStatus, HostBridge, HostError,
    HostResult, MonitorCtx, ServiceDomain, SpringSpec, TimerSpec, ViewNode,
};
use serde_json::{Value, json};

const EXT_ID: &str = "kylver.indicators";

#[derive(Debug)]
struct IndicatorsMockState {
    idle_inhibited: bool,
    dnd: bool,
    night_light_available: bool,
    night_light_enabled: bool,
    night_light_active: bool,
    night_light_mode: String,
    night_light_effective_kelvin: u32,
    night_light_target_kelvin: u32,
    night_light_set_mode_override: Option<String>,
    night_light_set_kelvin_override: Option<u32>,
    recording: bool,
    mic_active: bool,
    mic_normalized: f64,
    mic_dbfs: f64,
    caps_lock: bool,
    use_xkb_fallback: bool,
    next_timer_id: u64,
    service_calls: Vec<(ServiceDomain, String, Value)>,
    notification_calls: Vec<String>,
    registered_ipc_targets: Vec<String>,
    scheduled_timers: Vec<(String, TimerSpec)>,
    cancelled_timers: Vec<String>,
}

impl Default for IndicatorsMockState {
    fn default() -> Self {
        Self {
            idle_inhibited: false,
            dnd: false,
            night_light_available: true,
            night_light_enabled: false,
            night_light_active: false,
            night_light_mode: "off".to_owned(),
            night_light_effective_kelvin: 6500,
            night_light_target_kelvin: 4000,
            night_light_set_mode_override: None,
            night_light_set_kelvin_override: None,
            recording: false,
            mic_active: false,
            mic_normalized: 0.0,
            mic_dbfs: -90.0,
            caps_lock: false,
            use_xkb_fallback: false,
            next_timer_id: 0,
            service_calls: Vec::new(),
            notification_calls: Vec::new(),
            registered_ipc_targets: Vec::new(),
            scheduled_timers: Vec::new(),
            cancelled_timers: Vec::new(),
        }
    }
}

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
        if ext_id == EXT_ID {
            self.lock_state()
                .registered_ipc_targets
                .push(target.to_owned());
        }
        Ok(())
    }

    fn timer_schedule(&self, ext_id: &str, spec: TimerSpec) -> HostResult<String> {
        let mut s = self.lock_state();
        s.next_timer_id += 1;
        let id = format!("timer-{}", s.next_timer_id);
        if ext_id == EXT_ID {
            s.scheduled_timers.push((id.clone(), spec));
        }
        Ok(id)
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
        if ext_id == EXT_ID {
            s.service_calls
                .push((domain, method.to_owned(), params.clone()));
        }

        match (domain, method) {
            (ServiceDomain::Idle, "is_inhibited") => Ok(Value::Bool(s.idle_inhibited)),
            (ServiceDomain::Idle, "toggle" | "toggle_stay_awake") => {
                s.idle_inhibited = !s.idle_inhibited;
                Ok(json!({
                    "stay_awake": s.idle_inhibited,
                    "inhibited": s.idle_inhibited,
                    "active_inhibitors": 0,
                    "app_inhibitors": []
                }))
            }
            (ServiceDomain::Idle, "set_inhibited" | "set_stay_awake") => {
                if let Some(val) = params.as_bool() {
                    s.idle_inhibited = val;
                } else if let Some(val) = params.get("inhibited").and_then(Value::as_bool) {
                    s.idle_inhibited = val;
                }
                Ok(json!({
                    "stay_awake": s.idle_inhibited,
                    "inhibited": s.idle_inhibited,
                    "active_inhibitors": 0,
                    "app_inhibitors": []
                }))
            }
            (ServiceDomain::Compositor, "snapshot") => {
                if s.use_xkb_fallback {
                    Ok(json!({
                        "wayland_display": "wayland-test",
                        "active_workspace": 1,
                        "active_layout": "master",
                        "available_layouts": ["master"],
                        "shell_connected": true,
                        "theme_name": "kylver-dark",
                        "roundness_percent": 100,
                        "workspaces": [],
                        "windows": [],
                        "outputs": [],
                        "panels": [],
                        "xkb": { "caps_lock": s.caps_lock }
                    }))
                } else {
                    Ok(json!({
                        "wayland_display": "wayland-test",
                        "active_workspace": 1,
                        "active_layout": "master",
                        "available_layouts": ["master"],
                        "shell_connected": true,
                        "theme_name": "kylver-dark",
                        "roundness_percent": 100,
                        "workspaces": [],
                        "windows": [],
                        "outputs": [],
                        "panels": [],
                        "keyboard_locks": {
                            "caps_lock": s.caps_lock,
                            "num_lock": false
                        }
                    }))
                }
            }
            (ServiceDomain::Compositor, "night_light_get" | "night_light_status") => {
                if !s.night_light_available {
                    return Err(HostError::Unsupported("night_light unavailable".to_owned()));
                }
                Ok(json!({
                    "enabled": s.night_light_enabled,
                    "active": s.night_light_active,
                    "mode": s.night_light_mode,
                    "effective_kelvin": s.night_light_effective_kelvin,
                    "target_night_kelvin": s.night_light_target_kelvin,
                    "hardware_ctm_active": s.night_light_active,
                    "yielded_outputs": []
                }))
            }
            (ServiceDomain::Compositor, "toggle_night_light") => {
                s.night_light_available = true;
                s.night_light_enabled = !s.night_light_enabled;
                s.night_light_active = s.night_light_enabled;
                s.night_light_mode = if s.night_light_enabled {
                    "manual".to_owned()
                } else {
                    "off".to_owned()
                };
                s.night_light_effective_kelvin = if s.night_light_enabled {
                    s.night_light_target_kelvin
                } else {
                    6500
                };
                Ok(json!({
                    "ok": true,
                    "enabled": s.night_light_enabled,
                    "temperature_k": s.night_light_target_kelvin,
                    "kelvin": s.night_light_target_kelvin,
                    "mode": s.night_light_mode
                }))
            }
            (ServiceDomain::Compositor, "night_light_set" | "set_night_light") => {
                s.night_light_available = true;
                if let Some(enabled) = params.get("enabled").and_then(Value::as_bool) {
                    s.night_light_enabled = enabled;
                    s.night_light_active = enabled;
                }
                if let Some(k) = s.night_light_set_kelvin_override {
                    s.night_light_target_kelvin = k.clamp(1700, 6500);
                } else if let Some(k) = params
                    .get("kelvin")
                    .or_else(|| params.get("temperature_k"))
                    .and_then(Value::as_u64)
                    && k > 0
                {
                    s.night_light_target_kelvin = (k as u32).clamp(1700, 6500);
                }
                s.night_light_mode = if s.night_light_enabled {
                    s.night_light_set_mode_override
                        .clone()
                        .unwrap_or_else(|| "manual".to_owned())
                } else {
                    "off".to_owned()
                };
                s.night_light_effective_kelvin = if s.night_light_enabled {
                    s.night_light_target_kelvin
                } else {
                    6500
                };
                Ok(json!({
                    "ok": true,
                    "enabled": s.night_light_enabled,
                    "temperature_k": s.night_light_target_kelvin,
                    "kelvin": s.night_light_target_kelvin,
                    "mode": s.night_light_mode
                }))
            }
            (ServiceDomain::Capture, "status") => Ok(json!({
                "status": {
                    "recording": s.recording,
                    "audio": "mic",
                    "fps": 60,
                    "include_cursor": true,
                    "elapsed_ms": 0,
                    "frames_written": 0
                },
                "recent": []
            })),
            (ServiceDomain::Capture, "record_stop") => {
                s.recording = false;
                Ok(json!({ "ok": true }))
            }
            (ServiceDomain::Capture, "open_overlay") => Ok(json!({ "ok": true })),
            (ServiceDomain::PipeWire, "peak_level") => Ok(json!({
                "active": s.mic_active,
                "dbfs": s.mic_dbfs,
                "normalized": s.mic_normalized
            })),
            _ => Ok(json!({ "ok": true })),
        }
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

fn horizontal_ctx() -> MonitorCtx {
    MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        vertical: false,
        reduce_motion: false,
        ..MonitorCtx::default()
    }
}

fn vertical_ctx() -> MonitorCtx {
    MonitorCtx {
        monitor_name: "DP-1".to_owned(),
        bar_position: "left".to_owned(),
        vertical: true,
        reduce_motion: false,
        ..MonitorCtx::default()
    }
}

fn find_node_by_key<'a>(node: &'a ViewNode, target_key: &str) -> Option<&'a ViewNode> {
    let key = match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Box { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Grid { props, .. }
        | ViewNode::BarIconButton { props, .. }
        | ViewNode::Text { props, .. }
        | ViewNode::Icon { props, .. }
        | ViewNode::Dot { props, .. } => props.events.key.as_deref(),
        _ => None,
    };
    if key == Some(target_key) {
        return Some(node);
    }
    let children: &[ViewNode] = match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Box { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. } => children,
        _ => &[],
    };
    for child in children {
        if let Some(found) = find_node_by_key(child, target_key) {
            return Some(found);
        }
    }
    None
}

fn collect_bar_buttons<'a>(node: &'a ViewNode, out: &mut Vec<&'a ViewNode>) {
    match node {
        ViewNode::BarIconButton { .. } => out.push(node),
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Box { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. } => {
            for child in children {
                collect_bar_buttons(child, out);
            }
        }
        _ => {}
    }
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
    assert!(manifest.has_kind(ExtensionKind::Bar));
    assert_eq!(manifest.kinds.len(), 1);

    for cap in [
        ExtensionCapability::Idle,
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

    assert_eq!(manifest.defaults.get("section"), Some(&json!("center-end")));
    assert_eq!(manifest.defaults.get("priority"), Some(&json!(0)));
    assert_eq!(manifest.defaults.get("always_show"), Some(&json!(false)));
    assert_eq!(manifest.defaults.get("hover_reveal"), Some(&json!(false)));
    assert_eq!(
        manifest.defaults.get("items"),
        Some(&json!([
            "screen_recording",
            "caps_lock",
            "night_light",
            "dnd",
            "stay_awake"
        ]))
    );

    let schema_keys: Vec<&str> = manifest
        .settings_schema
        .iter()
        .map(|f| f.key.as_str())
        .collect();
    assert_eq!(schema_keys, vec!["always_show", "hover_reveal", "items"]);

    let state = bridge.lock_state();
    assert!(state.registered_ipc_targets.iter().any(|t| t == EXT_ID));
    assert!(state.registered_ipc_targets.iter().any(|t| t == "idle"));
    assert!(
        state
            .registered_ipc_targets
            .iter()
            .any(|t| t == "nightlight")
    );
    assert!(
        state.scheduled_timers.is_empty(),
        "indicators extension must schedule ZERO timers at idle"
    );
}

#[test]
fn render_bar_returns_none_when_all_five_indicators_inactive_by_default() {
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
fn each_active_indicator_renders_accurate_pill_in_horizontal_and_vertical_orientations() {
    let bridge = Arc::new(IndicatorsMockBridge::default());
    let mut mgr = load_manager(Arc::clone(&bridge));

    // Activate all 5 indicators via reactive host events.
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

    for (ctx, expect_vertical) in [(horizontal_ctx(), false), (vertical_ctx(), true)] {
        let Some(root) = mgr.render_bar(EXT_ID, &ctx) else {
            panic!("expected ViewNode when all 5 indicators are active");
        };

        if expect_vertical {
            assert!(
                matches!(root, ViewNode::Col { .. }),
                "vertical bar must render root as ViewNode::Col, got {root:?}"
            );
            assert!(
                matches!(
                    find_node_by_key(&root, "indicators.active_block"),
                    Some(ViewNode::Col { .. })
                ),
                "vertical active_block must be ViewNode::Col"
            );
        } else {
            assert!(
                matches!(root, ViewNode::Row { .. }),
                "horizontal bar must render root as ViewNode::Row, got {root:?}"
            );
            assert!(
                matches!(
                    find_node_by_key(&root, "indicators.active_block"),
                    Some(ViewNode::Row { .. })
                ),
                "horizontal active_block must be ViewNode::Row"
            );
        }

        // 1. Stay Awake
        let Some(ViewNode::BarIconButton {
            glyph,
            active,
            opacity,
            props,
            ..
        }) = find_node_by_key(&root, "indicator.stay_awake")
        else {
            panic!("missing indicator.stay_awake BarIconButton");
        };
        assert_eq!(glyph.as_deref(), Some("\u{ef59}"));
        assert!(*active);
        assert!(
            matches!(opacity, Some(op) if (*op - 1.0).abs() < 1e-4),
            "expected opacity 1.0, got {opacity:?}"
        );
        assert_eq!(props.events.tooltip.as_deref(), Some("Stay Awake: On"));
        assert!(props.events.on_press.is_some());

        // 2. Do Not Disturb
        let Some(ViewNode::BarIconButton {
            glyph,
            active,
            props,
            ..
        }) = find_node_by_key(&root, "indicator.dnd")
        else {
            panic!("missing indicator.dnd BarIconButton");
        };
        assert_eq!(glyph.as_deref(), Some("\u{f009b}"));
        assert!(*active);
        assert_eq!(props.events.tooltip.as_deref(), Some("Do Not Disturb: On"));
        assert!(props.events.on_press.is_some());

        // 3. Night Light
        let Some(ViewNode::BarIconButton {
            glyph,
            active,
            props,
            ..
        }) = find_node_by_key(&root, "indicator.night_light")
        else {
            panic!("missing indicator.night_light BarIconButton");
        };
        assert_eq!(glyph.as_deref(), Some("\u{f050e}"));
        assert!(*active);
        assert_eq!(props.events.tooltip.as_deref(), Some("Night Light (4000K)"));
        assert!(props.events.on_press.is_some());

        // 4. Screen Recording (Stack with mic pulse Dot + urgent BarIconButton)
        assert!(
            matches!(
                find_node_by_key(&root, "indicator.screen_recording"),
                Some(ViewNode::Stack { .. })
            ),
            "active screen_recording must render inside a ViewNode::Stack"
        );
        let Some(ViewNode::Dot { fill, .. }) =
            find_node_by_key(&root, "indicator.screen_recording.mic_pulse")
        else {
            panic!("missing mic_pulse Dot");
        };
        assert_eq!(fill.as_deref(), Some("urgent"));
        let Some(ViewNode::BarIconButton {
            glyph,
            color,
            active,
            props,
            ..
        }) = find_node_by_key(&root, "indicator.screen_recording.btn")
        else {
            panic!("missing screen_recording button");
        };
        assert_eq!(glyph.as_deref(), Some("\u{f0ec2}"));
        assert_eq!(color.as_deref(), Some("urgent"));
        assert!(*active);
        assert_eq!(
            props.events.tooltip.as_deref(),
            Some("Recording screen (click to stop)")
        );
        assert!(props.events.on_press.is_some());

        // 5. Caps Lock (urgent non-clickable pill)
        let Some(ViewNode::BarIconButton {
            glyph,
            label,
            color,
            active,
            props,
            ..
        }) = find_node_by_key(&root, "indicator.caps_lock")
        else {
            panic!("missing indicator.caps_lock BarIconButton");
        };
        assert_eq!(glyph.as_deref(), Some("\u{f0a9b}"));
        assert_eq!(color.as_deref(), Some("urgent"));
        assert!(*active);
        assert_eq!(props.events.tooltip.as_deref(), Some("Caps Lock: On"));
        assert!(
            props.events.on_press.is_none(),
            "caps_lock pill must NOT have an on_press action"
        );
        if expect_vertical {
            assert!(label.is_none());
        } else {
            assert_eq!(label.as_deref(), Some("CAPS"));
        }
    }

    // Verify `xkb.caps_lock` fallback also updates Caps Lock state cleanly.
    let _ = mgr.deliver_event(
        "compositor.changed",
        json!({ "xkb": { "caps_lock": false } }),
    );
    let Some(after_xkb_off) = mgr.render_bar(EXT_ID, &horizontal_ctx()) else {
        panic!("expected other 4 pills to remain active");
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

    // 1. Stay Awake click -> idle.toggle
    if let Err(err) = mgr.dispatch_action(EXT_ID, "indicator_click", json!({ "id": "stay_awake" }))
    {
        panic!("stay_awake click failed: {err}");
    }
    // 2. DND click -> notifications.toggle_dnd
    if let Err(err) = mgr.dispatch_action(EXT_ID, "indicator_click", json!({ "id": "dnd" })) {
        panic!("dnd click failed: {err}");
    }
    // 3. Night Light click -> compositor.toggle_night_light
    if let Err(err) = mgr.dispatch_action(EXT_ID, "indicator_click", json!({ "id": "night_light" }))
    {
        panic!("night_light click failed: {err}");
    }
    // 4. Screen Recording click while active -> capture.record_stop
    if let Err(err) = mgr.dispatch_action(
        EXT_ID,
        "indicator_click",
        json!({ "id": "screen_recording" }),
    ) {
        panic!("screen_recording click failed: {err}");
    }

    let before_caps_calls = bridge.lock_state().service_calls.len();
    let before_caps_notif = bridge.lock_state().notification_calls.len();

    // 5. Caps Lock click -> ignored (clickable = false)
    if let Err(err) = mgr.dispatch_action(EXT_ID, "indicator_click", json!({ "id": "caps_lock" })) {
        panic!("caps_lock click should be a safe no-op: {err}");
    }

    let state = bridge.lock_state();
    assert!(
        state
            .service_calls
            .iter()
            .any(|(d, m, _)| *d == ServiceDomain::Idle && m == "toggle"),
        "expected idle.toggle call, got: {:?}",
        state.service_calls
    );
    assert!(
        state.notification_calls.iter().any(|m| m == "toggle_dnd"),
        "expected notifications.toggle_dnd call, got: {:?}",
        state.notification_calls
    );
    assert!(
        state
            .service_calls
            .iter()
            .any(|(d, m, _)| *d == ServiceDomain::Compositor && m == "toggle_night_light"),
        "expected compositor.toggle_night_light call, got: {:?}",
        state.service_calls
    );
    assert!(
        state
            .service_calls
            .iter()
            .any(|(d, m, _)| *d == ServiceDomain::Capture && m == "record_stop"),
        "expected capture.record_stop call, got: {:?}",
        state.service_calls
    );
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

        let Some(root) = mgr.render_bar(EXT_ID, &horizontal_ctx()) else {
            panic!("expected recording ViewNode");
        };
        let Some(ViewNode::Dot {
            diameter,
            fill,
            props,
            ..
        }) = find_node_by_key(&root, "indicator.screen_recording.mic_pulse")
        else {
            panic!("missing indicator.screen_recording.mic_pulse Dot");
        };
        assert!(
            (*diameter - expected_diameter).abs() < 1e-4,
            "normalized={normalized}: expected diameter {expected_diameter}, got {diameter}"
        );
        let expected_offset = (21.0 - expected_diameter) / 2.0;
        assert!(
            matches!(props.style.x, Some(x) if (x - expected_offset).abs() < 1e-4),
            "normalized={normalized}: expected mic_pulse x={expected_offset}, got {:?}",
            props.style.x
        );
        assert!(
            matches!(props.style.y, Some(y) if (y - expected_offset).abs() < 1e-4),
            "normalized={normalized}: expected mic_pulse y={expected_offset}, got {:?}",
            props.style.y
        );
        assert_eq!(fill.as_deref(), Some("urgent"));
        assert_eq!(
            props.style.motion,
            Some(SpringSpec::Preset("snap".to_owned())),
            "default motion must be snap"
        );

        let reduced_ctx = MonitorCtx {
            reduce_motion: true,
            ..horizontal_ctx()
        };
        let Some(reduced_root) = mgr.render_bar(EXT_ID, &reduced_ctx) else {
            panic!("expected recording ViewNode under reduce_motion");
        };
        let Some(ViewNode::Dot {
            diameter: reduced_diameter,
            props: reduced_props,
            ..
        }) = find_node_by_key(&reduced_root, "indicator.screen_recording.mic_pulse")
        else {
            panic!("missing mic_pulse Dot under reduce_motion");
        };
        assert!((*reduced_diameter - expected_diameter).abs() < 1e-4);
        assert!(
            matches!(reduced_props.style.x, Some(x) if (x - expected_offset).abs() < 1e-4),
            "reduce_motion mic_pulse x mismatch: {:?}",
            reduced_props.style.x
        );
        assert!(
            matches!(reduced_props.style.y, Some(y) if (y - expected_offset).abs() < 1e-4),
            "reduce_motion mic_pulse y mismatch: {:?}",
            reduced_props.style.y
        );
        assert_eq!(
            reduced_props.style.motion,
            Some(SpringSpec::Preset("none".to_owned())),
            "reduce_motion must disable spring motion on mic_pulse dot"
        );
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
        panic!("expected dnd and stay_awake in always_show mode");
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

    // 1. `always_show = true` renders the 3 revealable inactive toggles at 0.45 opacity,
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
        3,
        "expected exactly 3 revealable toggles (night_light, dnd, stay_awake)"
    );
    for key in [
        "indicator.night_light",
        "indicator.dnd",
        "indicator.stay_awake",
    ] {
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
    if let Err(err) = mgr.dispatch_action(EXT_ID, "hover_change", json!({ "hovered": true })) {
        panic!("hover enter failed: {err}");
    }
    let Some(hover_root) = mgr.render_bar(EXT_ID, &horizontal_ctx()) else {
        panic!("hover enter must reveal dimmed toggles");
    };
    assert!(find_node_by_key(&hover_root, "indicators.inactive_block").is_some());

    // Hover leave -> schedules 120ms `indicators.collapse` timer; stays revealed until fired.
    if let Err(err) = mgr.dispatch_action(EXT_ID, "hover_change", json!({ "hovered": false })) {
        panic!("hover leave failed: {err}");
    }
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
    if let Err(err) = mgr.dispatch_action(EXT_ID, "hover_change", json!({ "hovered": true })) {
        panic!("hover re-enter failed: {err}");
    }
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

    // Leave hover again -> schedules second 120ms timer; firing it collapses back to None.
    if let Err(err) = mgr.dispatch_action(EXT_ID, "hover_change", json!({ "hovered": false })) {
        panic!("second hover leave failed: {err}");
    }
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
    if let Err(err) = mgr.dispatch_action(EXT_ID, "hover_change", json!({ "hovered": true })) {
        panic!("third hover enter failed: {err}");
    }
    if let Err(err) = mgr.dispatch_action(EXT_ID, "hover_change", json!({ "hovered": false })) {
        panic!("third hover leave failed: {err}");
    }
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

    // --- `idle` IPC target ---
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

    // --- `nightlight` IPC target ---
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

    // --- `kylver.indicators` IPC target ---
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
    assert_eq!(summary["indicators"]["stay_awake"], json!(true));
    assert_eq!(summary["indicators"]["night_light"], json!(true));
    assert_eq!(summary["indicators"]["dnd"], json!(false));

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
    assert_eq!(res_with_k["active"], json!(true));
    assert_eq!(res_with_k["mode"], json!("schedule"));
    assert_eq!(res_with_k["temperature"], json!(3400));
    assert_eq!(res_with_k["effective_kelvin"], json!(3400));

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
    assert_eq!(res_no_k["active"], json!(true));
    assert_eq!(res_no_k["mode"], json!("auto-solar"));
    assert_eq!(res_no_k["temperature"], json!(3200));
    assert_eq!(res_no_k["effective_kelvin"], json!(3200));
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
    if let Err(err) = mgr.dispatch_action(EXT_ID, "hover_change", json!({ "hovered": true })) {
        panic!("hover enter failed: {err}");
    }
    if let Err(err) = mgr.dispatch_action(EXT_ID, "hover_change", json!({ "hovered": false })) {
        panic!("hover leave failed: {err}");
    }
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
    if let Err(err) = mgr.dispatch_action(EXT_ID, "hover_change", json!({ "hovered": true })) {
        panic!("second hover enter failed: {err}");
    }
    if let Err(err) = mgr.dispatch_action(EXT_ID, "hover_change", json!({ "hovered": false })) {
        panic!("second hover leave failed: {err}");
    }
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
