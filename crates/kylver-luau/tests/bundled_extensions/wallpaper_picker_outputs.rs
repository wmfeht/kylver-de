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

fn open_per_monitor_picker(
    outputs_info: Option<Value>,
    fail_outputs: bool,
    monitor_name: &str,
) -> (Arc<RealisticMockHostBridge>, ExtensionManager, ModalCtx) {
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
    let modal_ctx = ModalCtx {
        monitor_name: monitor_name.to_owned(),
        corner_radius: 8.0,
        ..default_test_modal_ctx()
    };
    let open = mgr
        .on_modal_open(MODAL_ID, json!({}), &modal_ctx)
        .expect("open picker");
    assert!(!open.cancel);
    (bridge, mgr, modal_ctx)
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
    let outputs_info = json!({
        "available": true,
        "mode": "per-monitor",
        "default_wallpaper": WP_A,
        "span_wallpaper": WP_A,
        "outputs": [
            { "name": "DP-1", "wallpaper": WP_A, "source": "fallback" },
            { "name": "eDP-1", "wallpaper": WP_B, "source": "override" }
        ],
        "mirrored": {}
    });
    let (_bridge, mut mgr, ctx) = open_per_monitor_picker(Some(outputs_info), false, "DP-1");

    let tree_dp1 = mgr.render_modal(MODAL_ID, &ctx).expect("render DP-1");
    let mut keys = Vec::new();
    collect_keys(&tree_dp1, &mut keys);
    assert!(keys.contains(&"wp-output-selector"), "{keys:?}");
    assert!(keys.contains(&"wp-target:all"), "{keys:?}");
    assert!(keys.contains(&"wp-target:DP-1"), "{keys:?}");
    assert!(keys.contains(&"wp-target:eDP-1"), "{keys:?}");
    assert!(keys.contains(&"wp-active-badge:/tmp/wp/a.png"), "{keys:?}");
    assert!(!keys.contains(&"wp-active-badge:/tmp/wp/b.png"), "{keys:?}");

    mgr.on_action(MODAL_ID, "set_target_output", json!({ "output": "eDP-1" }))
        .expect("switch to eDP-1");
    let tree_edp1 = mgr.render_modal(MODAL_ID, &ctx).expect("render eDP-1");
    let mut keys = Vec::new();
    collect_keys(&tree_edp1, &mut keys);
    assert!(keys.contains(&"wp-active-badge:/tmp/wp/b.png"), "{keys:?}");
    assert!(!keys.contains(&"wp-active-badge:/tmp/wp/a.png"), "{keys:?}");

    mgr.on_action(MODAL_ID, "set_target_output", json!({ "output": "all" }))
        .expect("switch to all");
    let tree_all = mgr.render_modal(MODAL_ID, &ctx).expect("render All");
    let mut keys = Vec::new();
    collect_keys(&tree_all, &mut keys);
    assert!(keys.contains(&"wp-active-badge:/tmp/wp/a.png"), "{keys:?}");
    assert!(!keys.contains(&"wp-active-badge:/tmp/wp/b.png"), "{keys:?}");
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
    let (bridge, mut mgr, ctx) = open_per_monitor_picker(Some(outputs_info), false, "HDMI-A-1");

    let tree = mgr.render_modal(MODAL_ID, &ctx).expect("render");
    let mut keys = Vec::new();
    collect_keys(&tree, &mut keys);
    assert!(keys.contains(&"wp-output-selector"), "{keys:?}");
    assert!(keys.contains(&"wp-target:all"), "{keys:?}");
    assert!(keys.contains(&"wp-target:DP-1"), "{keys:?}");
    assert!(!keys.contains(&"wp-target:HDMI-A-1"), "{keys:?}");
    assert!(keys.contains(&"wp-active-badge:/tmp/wp/b.png"), "{keys:?}");

    assert!(mgr.on_modal_key(MODAL_ID, json!({ "key": "Enter" })));
    let state = bridge.lock_state();
    assert!(
        state
            .service_calls
            .iter()
            .any(|(ext, dom, method, params)| {
                ext == MODAL_ID
                    && *dom == ServiceDomain::Theme
                    && method == "set_background"
                    && params.to_string().contains("DP-1")
                    && !params.to_string().contains("HDMI-A-1")
            }),
        "expected apply on mirror source DP-1, got {:?}",
        state.service_calls
    );
}

#[test]
fn per_monitor_explains_unavailable_outputs_and_no_independent_displays() {
    let (_bridge, mut mgr, ctx) = open_per_monitor_picker(None, true, "");
    let tree = mgr.render_modal(MODAL_ID, &ctx).expect("render error");
    let mut keys = Vec::new();
    collect_keys(&tree, &mut keys);
    assert!(keys.contains(&"wp-output-unavailable"), "{keys:?}");
    let texts = texts_in(&tree);
    assert!(
        texts.iter().any(|t| t.contains("Output list unavailable")),
        "{texts:?}"
    );

    let (_bridge, mut mgr_fb, ctx_fb) = open_per_monitor_picker(None, true, "DP-2");
    let tree_fb = mgr_fb.render_modal(MODAL_ID, &ctx_fb).expect("render fb");
    let mut keys = Vec::new();
    collect_keys(&tree_fb, &mut keys);
    assert!(keys.contains(&"wp-target:all"), "{keys:?}");
    assert!(keys.contains(&"wp-target:DP-2"), "{keys:?}");
    assert!(keys.contains(&"wp-output-unavailable"), "{keys:?}");
    mgr_fb
        .on_action(MODAL_ID, "set_target_output", json!({ "output": "all" }))
        .expect("switch to all while unavailable");
    let tree_after = mgr_fb
        .render_modal(MODAL_ID, &ctx_fb)
        .expect("render after all");
    let mut keys = Vec::new();
    collect_keys(&tree_after, &mut keys);
    assert!(keys.contains(&"wp-target:DP-2"), "{keys:?}");

    let empty_avail = json!({
        "available": true,
        "mode": "per-monitor",
        "default_wallpaper": WP_A,
        "span_wallpaper": WP_A,
        "outputs": [],
        "mirrored": {}
    });
    let (_bridge, mut mgr_empty, ctx_empty) =
        open_per_monitor_picker(Some(empty_avail), false, "DP-1");
    let tree_empty = mgr_empty
        .render_modal(MODAL_ID, &ctx_empty)
        .expect("render empty");
    let texts = texts_in(&tree_empty);
    assert!(
        texts.iter().any(|t| t.contains("No independent displays")),
        "{texts:?}"
    );
}
