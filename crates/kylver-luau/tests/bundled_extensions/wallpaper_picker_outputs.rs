// SPDX-License-Identifier: MIT

use super::*;
use kylver_luau::ExtensionCapability;

const MODAL_ID: &str = "kylver.wallpaper-picker";
const WP_A: &str = "/tmp/wp/a.png";
const WP_B: &str = "/tmp/wp/b.png";

fn sample_wp(path: &str, label: &str, is_active: bool) -> Value {
    json!({
        "path": path,
        "filename": label,
        "label": label,
        "theme_slug": "",
        "is_user": true,
        "is_video": false,
        "is_active": is_active,
        "thumbnail_path": null,
        "width": 1920,
        "height": 1080,
        "file_size": 100_000
    })
}

fn collect_keys<'a>(node: &'a ViewNode, out: &mut Vec<&'a str>) {
    let key = match node {
        ViewNode::Box { props, .. }
        | ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Text { props, .. }
        | ViewNode::Button { props, .. } => props.events.key.as_deref(),
        _ => None,
    };
    if let Some(k) = key {
        out.push(k);
    }
    for child in container_children(node) {
        collect_keys(child, out);
    }
}

struct PickerExpectation<'a> {
    required: &'a [&'a str],
    forbidden: &'a [&'a str],
    active_wp: &'a str,
    inactive_wp: &'a str,
}

struct ReconcileTarget {
    next_outputs: Value,
    expected_pill: &'static str,
    forbidden_pill: &'static str,
    active_wp: &'static str,
    inactive_wp: &'static str,
}

struct PickerHarness {
    bridge: Arc<RealisticMockHostBridge>,
    mgr: ExtensionManager,
    ctx: ModalCtx,
}

impl PickerHarness {
    fn open(outputs_info: Option<Value>, fail_outputs: bool, monitor_name: &str) -> Self {
        let bridge = Arc::new(RealisticMockHostBridge::default());
        {
            let mut s = bridge.lock_state();
            s.wallpapers = Some(vec![
                sample_wp(WP_A, "A", true),
                sample_wp(WP_B, "B", false),
            ]);
            s.wallpaper_mode = Some("per-monitor".to_owned());
            s.wallpaper_outputs_info = outputs_info;
            s.fail_wallpaper_outputs = fail_outputs;
        }
        let mut mgr = bundled_manager(bridge.clone());
        assert!(mgr.discover_and_load().is_empty());
        let ctx = ModalCtx {
            monitor_name: monitor_name.to_owned(),
            corner_radius: 8.0,
            ..default_test_modal_ctx()
        };
        let open = mgr
            .on_modal_open(MODAL_ID, json!({}), &ctx)
            .expect("open picker");
        assert!(!open.cancel);
        Self { bridge, mgr, ctx }
    }

    fn render_keys(&mut self) -> Vec<String> {
        let tree = self
            .mgr
            .render_modal(MODAL_ID, &self.ctx)
            .expect("render picker");
        let mut keys = Vec::new();
        collect_keys(&tree, &mut keys);
        keys.into_iter().map(str::to_owned).collect()
    }

    fn render_texts(&mut self) -> Vec<String> {
        let tree = self
            .mgr
            .render_modal(MODAL_ID, &self.ctx)
            .expect("render picker");
        texts_in(&tree).into_iter().map(str::to_owned).collect()
    }

    fn check_view(&mut self, exp: PickerExpectation<'_>) {
        let keys = self.render_keys();
        let active = format!("wp-active-badge:{}", exp.active_wp);
        let inactive = format!("wp-active-badge:{}", exp.inactive_wp);
        let missing: Vec<_> = exp
            .required
            .iter()
            .copied()
            .chain(std::iter::once(active.as_str()))
            .filter(|k| !keys.iter().any(|got| got == k))
            .collect();
        let present: Vec<_> = exp
            .forbidden
            .iter()
            .copied()
            .chain(std::iter::once(inactive.as_str()))
            .filter(|k| keys.iter().any(|got| got == k))
            .collect();
        assert!(
            missing.is_empty() && present.is_empty(),
            "missing={missing:?}, unexpected={present:?}, keys={keys:?}"
        );
    }

    fn check_keys(&mut self, required: &[&str], forbidden: &[&str]) {
        let keys = self.render_keys();
        let missing: Vec<_> = required
            .iter()
            .copied()
            .filter(|k| !keys.iter().any(|got| got == k))
            .collect();
        let present: Vec<_> = forbidden
            .iter()
            .copied()
            .filter(|k| keys.iter().any(|got| got == k))
            .collect();
        assert!(
            missing.is_empty() && present.is_empty(),
            "missing={missing:?}, unexpected={present:?}, keys={keys:?}"
        );
    }

    fn apply_and_check(&mut self, shift: bool, expected_target: &str) {
        assert!(
            self.mgr
                .on_modal_key(MODAL_ID, json!({ "key": "Enter", "shift": shift }))
        );
        let state = self.bridge.lock_state();
        let last_apply = state
            .service_calls
            .iter()
            .rev()
            .find(|(ext, dom, method, _)| {
                ext == MODAL_ID && *dom == ServiceDomain::Theme && method == "set_background"
            });
        let output = last_apply
            .and_then(|(_, _, _, params)| params.get(1))
            .and_then(|opts| opts.get("output"))
            .and_then(Value::as_str);
        assert_eq!(
            output,
            Some(expected_target),
            "expected apply on {expected_target}, got {:?}",
            state.service_calls
        );
    }

    fn check_reconcile(
        &mut self,
        target: ReconcileTarget,
        trigger: impl FnOnce(&mut ExtensionManager),
    ) {
        self.bridge.lock_state().wallpaper_outputs_info = Some(target.next_outputs);
        trigger(&mut self.mgr);
        self.check_view(PickerExpectation {
            required: &[target.expected_pill],
            forbidden: &[target.forbidden_pill],
            active_wp: target.active_wp,
            inactive_wp: target.inactive_wp,
        });
        let expected_name = target
            .expected_pill
            .strip_prefix("wp-target:")
            .unwrap_or(target.expected_pill);
        self.apply_and_check(true, expected_name);
    }
}

fn dual_outputs_payload(mode: &str) -> Value {
    json!({
        "available": true,
        "mode": mode,
        "default_wallpaper": WP_A,
        "span_wallpaper": WP_B,
        "outputs": [
            { "name": "DP-1", "wallpaper": WP_A, "source": "fallback" },
            { "name": "eDP-1", "wallpaper": WP_B, "source": "override" }
        ],
        "mirrored": {}
    })
}

#[test]
fn wallpaper_picker_manifest_omits_compositor_capability() {
    let bridge = Arc::new(RealisticMockHostBridge::default());
    let mut mgr = bundled_manager(bridge);
    assert!(mgr.discover_and_load().is_empty());
    let caps = &mgr
        .extension_manifest(MODAL_ID)
        .expect("manifest")
        .capabilities;
    assert!(caps.contains(&ExtensionCapability::Theme));
    assert!(!caps.contains(&ExtensionCapability::Compositor));
}

#[test]
fn per_monitor_selector_refreshes_checkmark_for_dp1_edp1_and_all() {
    let mut h = PickerHarness::open(Some(dual_outputs_payload("per-monitor")), false, "DP-1");
    h.check_view(PickerExpectation {
        required: &[
            "wp-output-selector",
            "wp-target:all",
            "wp-target:DP-1",
            "wp-target:eDP-1",
        ],
        forbidden: &[],
        active_wp: WP_A,
        inactive_wp: WP_B,
    });

    h.mgr
        .on_action(MODAL_ID, "set_target_output", json!({ "output": "eDP-1" }))
        .expect("switch to eDP-1");
    h.check_view(PickerExpectation {
        required: &[],
        forbidden: &[],
        active_wp: WP_B,
        inactive_wp: WP_A,
    });

    h.mgr
        .on_action(MODAL_ID, "set_target_output", json!({ "output": "all" }))
        .expect("switch to all");
    h.check_view(PickerExpectation {
        required: &[],
        forbidden: &[],
        active_wp: WP_A,
        inactive_wp: WP_B,
    });
}

#[test]
fn per_monitor_shows_single_independent_target_and_resolves_mirrored_monitor() {
    let outputs_info = json!({
        "available": true,
        "mode": "per-monitor",
        "default_wallpaper": WP_A,
        "span_wallpaper": WP_A,
        "outputs": [
            { "name": "DP-1", "wallpaper": WP_B, "source": "override" }
        ],
        "mirrored": { "HDMI-A-1": "DP-1" }
    });
    let mut h = PickerHarness::open(Some(outputs_info), false, "HDMI-A-1");
    h.check_view(PickerExpectation {
        required: &["wp-output-selector", "wp-target:all", "wp-target:DP-1"],
        forbidden: &["wp-target:HDMI-A-1"],
        active_wp: WP_B,
        inactive_wp: WP_A,
    });
    h.apply_and_check(false, "DP-1");
}

#[test]
fn per_monitor_explains_unavailable_outputs_and_no_independent_displays() {
    let mut h = PickerHarness::open(None, true, "");
    h.check_keys(&["wp-output-unavailable"], &[]);
    let texts = h.render_texts();
    assert!(
        texts.iter().any(|t| t.contains("Output list unavailable")),
        "{texts:?}"
    );

    let mut fb = PickerHarness::open(None, true, "DP-2");
    fb.check_keys(
        &["wp-target:all", "wp-target:DP-2", "wp-output-unavailable"],
        &[],
    );
    fb.mgr
        .on_action(MODAL_ID, "set_target_output", json!({ "output": "all" }))
        .expect("switch to all while unavailable");
    fb.check_keys(&["wp-target:DP-2"], &[]);

    let empty_avail = json!({
        "available": true,
        "mode": "per-monitor",
        "default_wallpaper": WP_A,
        "span_wallpaper": WP_A,
        "outputs": [],
        "mirrored": {}
    });
    let mut empty = PickerHarness::open(Some(empty_avail), false, "DP-1");
    let empty_texts = empty.render_texts();
    assert!(
        empty_texts
            .iter()
            .any(|t| t.contains("No independent displays")),
        "{empty_texts:?}"
    );
}

fn single_output_payload(name: &str, wallpaper: &str, source: &str, mirrored: Value) -> Value {
    json!({
        "available": true,
        "mode": "per-monitor",
        "default_wallpaper": wallpaper,
        "span_wallpaper": wallpaper,
        "outputs": [{ "name": name, "wallpaper": wallpaper, "source": source }],
        "mirrored": mirrored
    })
}

#[test]
fn reconciles_target_when_selected_output_becomes_mirrored_or_removed() {
    let mut mirrored =
        PickerHarness::open(Some(dual_outputs_payload("per-monitor")), false, "eDP-1");
    mirrored.check_reconcile(
        ReconcileTarget {
            next_outputs: single_output_payload(
                "DP-1",
                WP_A,
                "fallback",
                json!({ "eDP-1": "DP-1" }),
            ),
            expected_pill: "wp-target:DP-1",
            forbidden_pill: "wp-target:eDP-1",
            active_wp: WP_A,
            inactive_wp: WP_B,
        },
        |mgr| {
            let _ = mgr.deliver_event("background.changed", json!({}));
        },
    );

    let mut removed =
        PickerHarness::open(Some(dual_outputs_payload("per-monitor")), false, "eDP-1");
    removed.check_reconcile(
        ReconcileTarget {
            next_outputs: single_output_payload("HDMI-A-1", WP_B, "override", json!({})),
            expected_pill: "wp-target:HDMI-A-1",
            forbidden_pill: "wp-target:eDP-1",
            active_wp: WP_B,
            inactive_wp: WP_A,
        },
        |mgr| {
            mgr.on_action(MODAL_ID, "set_mode", json!({ "mode": "per-monitor" }))
                .expect("set_mode reconciles");
        },
    );
}

#[test]
fn reconciles_target_when_outputs_become_available_and_updates_external_mode() {
    let mut h = PickerHarness::open(None, true, "");
    h.check_keys(&["wp-output-unavailable"], &[]);

    h.bridge.lock_state().fail_wallpaper_outputs = false;
    h.check_reconcile(
        ReconcileTarget {
            next_outputs: dual_outputs_payload("per-monitor"),
            expected_pill: "wp-target:DP-1",
            forbidden_pill: "wp-output-unavailable",
            active_wp: WP_A,
            inactive_wp: WP_B,
        },
        |mgr| {
            let _ = mgr.deliver_event("theme.changed", json!({}));
        },
    );

    h.bridge.lock_state().wallpaper_outputs_info = Some(dual_outputs_payload("span"));
    let _ = h.mgr.deliver_event("background.changed", json!({}));
    h.check_view(PickerExpectation {
        required: &[],
        forbidden: &["wp-output-selector"],
        active_wp: WP_B,
        inactive_wp: WP_A,
    });
}

#[test]
fn preserves_target_and_matches_strip_when_outputs_become_unavailable() {
    let mut specific =
        PickerHarness::open(Some(dual_outputs_payload("per-monitor")), false, "eDP-1");
    specific.check_keys(&["wp-target:DP-1", "wp-target:eDP-1"], &[]);
    specific.bridge.lock_state().fail_wallpaper_outputs = true;
    let _ = specific.mgr.deliver_event("background.changed", json!({}));
    specific.check_keys(
        &[
            "wp-output-selector",
            "wp-target:all",
            "wp-target:eDP-1",
            "wp-output-unavailable",
        ],
        &["wp-target:DP-1"],
    );
    let specific_texts = specific.render_texts();
    assert!(
        specific_texts
            .iter()
            .any(|t| t == "Output list unavailable"),
        "{specific_texts:?}"
    );
    specific.apply_and_check(true, "eDP-1");

    let mut all = PickerHarness::open(Some(dual_outputs_payload("per-monitor")), false, "eDP-1");
    all.mgr
        .on_action(MODAL_ID, "set_target_output", json!({ "output": "all" }))
        .expect("switch to all");
    all.bridge.lock_state().fail_wallpaper_outputs = true;
    let _ = all.mgr.deliver_event("theme.changed", json!({}));
    all.check_keys(&["wp-output-unavailable"], &["wp-output-selector"]);
    let all_texts = all.render_texts();
    assert!(
        all_texts
            .iter()
            .any(|t| t.contains("Output list unavailable — changes apply to all displays.")),
        "{all_texts:?}"
    );
    all.apply_and_check(true, "all");
}
