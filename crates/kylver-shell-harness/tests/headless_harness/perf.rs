//! Layout and legibility of the opt-in performance widget with Rune's embedded fonts.

use kylver_services::{BarLayoutConfig, BarZone};
use kylver_shell_core::BarEdge;
use kylver_shell_harness::HeadlessHarness;
use kylver_shell_harness::fixtures::FixtureProfile;
use kylver_tokens::Rgba;
use serde_json::json;

use super::{offline_config, visible_texts};

fn placed_perf(edge: BarEdge, scale: f32) -> HeadlessHarness {
    let mut cfg = offline_config(FixtureProfile::Stress);
    cfg.edge = Some(edge);
    cfg.bar_height_scale = Some(scale);
    cfg.only_extensions = Some(vec!["kylver.perf".to_owned()]);
    let mut harness = HeadlessHarness::new(cfg).expect("initialize perf harness");
    let mut config = harness.hub().snapshot().config;
    let mut layout = BarLayoutConfig::default_bundled();
    layout.add_to_zone(BarZone::Right, "kylver.perf");
    config.bar.layout = Some(layout);
    harness.hub().set_config(config);
    harness.settle();
    harness
}

#[test]
fn horizontal_pill_clears_the_border_at_minimum_thickness() {
    for edge in [BarEdge::Top, BarEdge::Bottom] {
        let harness = placed_perf(edge, 0.5);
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

#[test]
fn cpu_text_contrasts_with_the_default_pill() {
    let harness = placed_perf(BarEdge::Top, 1.0);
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
        for scale in [0.5, 0.75, 1.0] {
            let mut harness = placed_perf(edge, scale);
            check_vertical(&mut harness, "14.8%", "15%");
            harness.trigger_event("compositor.changed", json!({"compositor_cpu_tenths": 1000}));
            check_vertical(&mut harness, "100.0%", "100%");
        }
    }
}

fn check_vertical(harness: &mut HeadlessHarness, cpu: &str, rounded: &str) {
    let [left, _, width, _] = harness.element_rect("status-bar-root").expect("bar");
    let reading = if width < 25.0 { rounded } else { cpu };
    for label in [format!("CPU\n{reading}"), "144\nFPS".to_owned()] {
        let metric = harness
            .elements()
            .into_iter()
            .find(|el| el.text.as_ref() == Some(&label))
            .unwrap_or_else(|| panic!("missing {label:?} in {:?}", visible_texts(harness)));
        let [x, _, w, _] = metric.rect;
        assert!(
            x >= left && x + w <= left + width,
            "{label:?} {x} + {w} outside bar {left} + {width}"
        );
    }
    assert!(harness.click_extension("kylver.perf"));
    let tooltip = format!("Compositor: 144 FPS · kylver CPU: {cpu}");
    assert!(visible_texts(harness).contains(&tooltip), "{tooltip}");
}
