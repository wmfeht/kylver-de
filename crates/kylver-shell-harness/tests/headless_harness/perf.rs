// SPDX-License-Identifier: MIT

use kylver_services::BarLayoutConfig;
use kylver_shell_core::BarEdge;
use kylver_shell_harness::HeadlessHarness;
use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_tokens::Rgba;
use serde_json::json;

use super::{offline_config, visible_texts, wait_for_tooltip};

const TEXT_SIZES: [f32; 4] = [8.0, 10.0, 12.0, 15.0];

fn placed_perf(edge: BarEdge, scale: f32, text_size: f32) -> HeadlessHarness {
    let mut cfg = offline_config(FixtureProfile::Stress);
    cfg.edge = Some(edge);
    cfg.bar_height_scale = Some(scale);
    cfg.only_extensions = Some(vec!["kylver.perf".to_owned()]);
    let mut harness = HeadlessHarness::new(cfg).expect("initialize perf harness");
    harness.hub().set_text_size(text_size).expect("text size");
    let mut config = harness.hub().snapshot().config;
    config.bar.layout = Some(BarLayoutConfig {
        left: Vec::new(),
        center_begin: Vec::new(),
        center: Vec::new(),
        center_end: Vec::new(),
        right: vec!["kylver.perf".to_owned()],
    });
    harness.hub().set_config(config);
    harness.settle();
    harness
}

#[test]
fn horizontal_pill_clears_the_border_at_minimum_thickness() {
    for edge in [BarEdge::Top, BarEdge::Bottom] {
        for text_size in TEXT_SIZES {
            let harness = placed_perf(edge, 0.5, text_size);
            let [_, top, _, height] = harness.element_rect("status-bar-root").expect("bar");
            let [_, y, _, h] = harness
                .element_rect("luau-bar:kylver.perf:kylver_perf_bar")
                .expect("performance pill");
            assert!(
                y >= top + 1.0 && y + h <= top + height - 1.0,
                "{edge:?} pill {y} + {h} outside bar {top} + {height}"
            );
            assert!(visible_texts(&harness).iter().any(|s| s == "CPU 14.8%"));
        }
    }
}

#[test]
fn cpu_text_contrasts_with_the_default_pill() {
    let harness = placed_perf(BarEdge::Top, 1.0, 12.0);
    let [x, y, w, h] = harness
        .element_rect("luau-bar:kylver.perf:perf_cpu")
        .expect("cpu label");
    let png = harness.render_software_png().expect("render bar");
    let image = image::load_from_memory(&png)
        .expect("decode bar")
        .to_rgba8();
    let pixel = |x, y| {
        let [r, g, b, _] = image.get_pixel(x, y).0;
        Rgba::from_rgb8(r, g, b)
    };
    let background = pixel((x + w + 2.0) as u32, (y + h / 2.0) as u32);
    let mut contrast = 0.0_f32;
    for row in y.ceil() as u32..(y + h) as u32 {
        for col in x.ceil() as u32..(x + w) as u32 {
            contrast = contrast.max(pixel(col, row).contrast_ratio(background));
        }
    }
    assert!(contrast >= 4.5, "CPU contrast {contrast}:1");
}

#[test]
fn vertical_metrics_fit_both_edges_at_compact_and_normal_widths() {
    for edge in [BarEdge::Left, BarEdge::Right] {
        for text_size in TEXT_SIZES {
            check_readings(edge, text_size);
        }
    }
}

fn check_readings(edge: BarEdge, text_size: f32) {
    for (scale, low, high) in [
        (0.5, "15%", "100%"),
        (0.75, "15%", "100%"),
        (1.0, "14.8%", "100.0%"),
    ] {
        let mut harness = placed_perf(edge, scale, text_size);
        check_vertical(&mut harness, "14.8%", low);
        harness.trigger_event("compositor.changed", json!({"compositor_cpu_tenths": 1000}));
        check_vertical(&mut harness, "100.0%", high);
    }
}

fn check_vertical(harness: &mut HeadlessHarness, cpu: &str, reading: &str) {
    let [left, _, width, _] = harness.element_rect("status-bar-root").expect("bar");
    let anchor = harness.anchor_rect("kylver.perf").expect("perf anchor");
    assert!(anchor.x >= left && anchor.x + anchor.width <= left + width);
    for label in [format!("CPU\n{reading}"), "144\nFPS".to_owned()] {
        let metric = harness
            .elements()
            .into_iter()
            .find(|el| {
                el.text
                    .as_ref()
                    .is_some_and(|s| s.replace("\n%", "%") == label)
            })
            .unwrap_or_else(|| panic!("missing {label:?} in {:?}", visible_texts(harness)));
        let [x, _, w, _] = metric.rect;
        assert_eq!(metric.accessible_name, metric.text);
        assert!(!metric.text_cut);
        assert!(
            x >= left && x + w <= left + width,
            "{label:?} {x} + {w} outside bar {left} + {width}"
        );
    }
    assert!(harness.click_extension("kylver.perf"));
    let tooltip = format!("Compositor: 144 FPS · kylver CPU: {cpu}");
    assert!(visible_texts(harness).contains(&tooltip), "{tooltip}");
}

#[test]
fn single_metric_accessible_name_keeps_the_unit() {
    for (size, disabled, tooltip, expected) in [
        (8.0, "show_cpu", "Compositor: 144 FPS", "144\nFPS"),
        (8.0, "show_fps", "kylver CPU: 100.0%", "CPU\n100\n%"),
        (10.0, "show_fps", "kylver CPU: 100.0%", "CPU\n100\n%"),
        (15.0, "show_fps", "kylver CPU: 100.0%", "CPU\n100%"),
    ] {
        let mut harness = placed_perf(BarEdge::Left, 0.5, size);
        harness.trigger_event("compositor.changed", json!({"compositor_cpu_tenths": 1000}));
        // Hover near the trailing edge so the pointer stays inside when one metric disappears.
        let rect = harness.anchor_rect("kylver.perf").expect("perf anchor");
        harness.click_point(rect.x + rect.width / 2.0, rect.y + rect.height - 4.0);
        let mut config = harness.hub().snapshot().config;
        config
            .extensions
            .set_extension_setting("kylver.perf", disabled, json!(false));
        harness.hub().set_config(config);
        wait_for_tooltip(&mut harness, tooltip);
        let names: Vec<_> = harness
            .elements()
            .into_iter()
            .filter(|el| el.path.contains("luau-bar-anchor:kylver.perf") && el.text.is_some())
            .filter_map(|el| el.accessible_name)
            .collect();
        assert_eq!(names, [expected]);
    }
}

#[test]
fn perf_on_event_skips_redraw_when_visible_metrics_are_unchanged() {
    let ext_dir =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions/kylver.perf");
    let mut mgr =
        kylver_luau::ExtensionManager::new(std::sync::Arc::new(kylver_luau::NoopHostBridge));
    mgr.load_extension_dir(&ext_dir, kylver_luau::ManifestSource::Bundled)
        .expect("load kylver.perf");
    let mon = kylver_luau::MonitorCtx::default();
    let _ = mgr.render_bar("kylver.perf", &mon);

    let first = mgr.deliver_event(
        "compositor.changed",
        json!({"compositor_fps": 60, "compositor_cpu_tenths": 15}),
    );
    assert_eq!(first, vec!["kylver.perf".to_owned()]);
    let _ = mgr.render_bar("kylver.perf", &mon);
    let renders_after_first = mgr.diagnostics("kylver.perf").expect("diag").bar_renders;

    let unchanged = mgr.deliver_event(
        "compositor.changed",
        json!({"compositor_fps": 60, "compositor_cpu_tenths": 15}),
    );
    assert!(
        unchanged.is_empty(),
        "unchanged perf snapshot must return false from on_event"
    );
    let _ = mgr.render_bar("kylver.perf", &mon);
    assert_eq!(
        mgr.diagnostics("kylver.perf").expect("diag").bar_renders,
        renders_after_first,
        "unchanged perf event must preserve bar render cache"
    );

    mgr.on_config_changed("kylver.perf", json!({"show_fps": false, "show_cpu": true}))
        .expect("update config");
    let _ = mgr.render_bar("kylver.perf", &mon);
    let fps_only = mgr.deliver_event(
        "compositor.changed",
        json!({"compositor_fps": 120, "compositor_cpu_tenths": 15}),
    );
    assert!(
        fps_only.is_empty(),
        "fps delta with show_fps = false must return false from on_event"
    );

    let cpu_changed = mgr.deliver_event(
        "compositor.changed",
        json!({"compositor_fps": 120, "compositor_cpu_tenths": 25}),
    );
    assert_eq!(cpu_changed, vec!["kylver.perf".to_owned()]);
}

fn collect_node_texts(node: &kylver_luau::ViewNode, out: &mut Vec<String>) {
    match node {
        kylver_luau::ViewNode::Text { text, .. } => out.push(text.clone()),
        kylver_luau::ViewNode::Row { children, .. }
        | kylver_luau::ViewNode::Col { children, .. }
        | kylver_luau::ViewNode::Stack { children, .. }
        | kylver_luau::ViewNode::Scroll { children, .. } => {
            for child in children {
                collect_node_texts(child, out);
            }
        }
        _ => {}
    }
}

#[test]
fn perf_renders_per_output_fps_and_shared_cpu_across_multiple_monitors() {
    let ext_dir =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions/kylver.perf");
    let mut mgr =
        kylver_luau::ExtensionManager::new(std::sync::Arc::new(kylver_luau::NoopHostBridge));
    mgr.load_extension_dir(&ext_dir, kylver_luau::ManifestSource::Bundled)
        .expect("load kylver.perf");

    let changed = mgr.deliver_event(
        "compositor.changed",
        json!({
            "compositor_fps": 144,
            "compositor_cpu_tenths": 23,
            "outputs": [
                { "name": "DP-1", "fps": 144 },
                { "name": "HDMI-A-1", "fps": 60 },
                { "name": "DP-2", "fps": 0 },
                { "name": "DP-3" }
            ]
        }),
    );
    assert_eq!(changed, vec!["kylver.perf".to_owned()]);

    let render_texts = |mgr: &mut kylver_luau::ExtensionManager, name: &str| {
        let ctx = kylver_luau::MonitorCtx {
            monitor_name: name.to_owned(),
            ..kylver_luau::MonitorCtx::default()
        };
        let node = mgr.render_bar("kylver.perf", &ctx).expect("bar node");
        let mut texts = Vec::new();
        collect_node_texts(&node, &mut texts);
        texts
    };

    assert_eq!(render_texts(&mut mgr, "DP-1"), ["144 FPS", "·", "CPU 2.3%"]);
    assert_eq!(
        render_texts(&mut mgr, "HDMI-A-1"),
        ["60 FPS", "·", "CPU 2.3%"]
    );
    assert_eq!(render_texts(&mut mgr, "DP-2"), ["0 FPS", "·", "CPU 2.3%"]);
    assert_eq!(render_texts(&mut mgr, "DP-3"), ["144 FPS", "·", "CPU 2.3%"]);

    // Updating only one monitor's FPS keeps other monitors accurate and preserves single CPU reading.
    let secondary_delta = mgr.deliver_event(
        "compositor.changed",
        json!({
            "compositor_fps": 144,
            "compositor_cpu_tenths": 23,
            "outputs": [
                { "name": "DP-1", "fps": 144 },
                { "name": "HDMI-A-1", "fps": 30 },
                { "name": "DP-2", "fps": 0 }
            ]
        }),
    );
    assert_eq!(secondary_delta, vec!["kylver.perf".to_owned()]);
    assert_eq!(render_texts(&mut mgr, "DP-1"), ["144 FPS", "·", "CPU 2.3%"]);
    assert_eq!(
        render_texts(&mut mgr, "HDMI-A-1"),
        ["30 FPS", "·", "CPU 2.3%"]
    );
}
