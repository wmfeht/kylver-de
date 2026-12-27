// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use kylver_luau::{ExtensionManager, NoopHostBridge, OverlayCtx};
use rune::ElementInfo;

use super::*;

struct Osd {
    tree: ViewNode,
    look: KylverLook,
}

impl LuauHostTarget for Osd {
    fn emit_shell_action(&mut self, _action: ShellAction) {}
}

fn render_osd(width: u32, font_scale: f32, payload: Value) -> Vec<ElementInfo> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions");
    let mut mgr = ExtensionManager::with_dirs(Arc::new(NoopHostBridge), Some(dir), None);
    assert!(mgr.discover_and_load().is_empty());
    mgr.deliver_event("osd.show", payload);
    let ctx = OverlayCtx {
        width,
        height: 640,
        font_scale,
        reduce_motion: true,
        ..OverlayCtx::default()
    };
    let tree = mgr.render_hud("kylver.osd", &ctx).expect("visible OSD");
    let look = KylverLook {
        base_font_size: 12.0 * font_scale,
        ..KylverLook::default()
    };
    let mut runtime = rune::Runtime::new(
        Osd { tree, look },
        |osd, _| {
            let ctx = RenderViewCtx::panel(&osd.look, "kylver.osd", Arc::new(NoopActionSink));
            render_view_node_for::<Osd>(&osd.tree, &ctx)
        },
        (width as f32, 640.0),
        rune::Env::new(true, 1.0),
    );
    let _ = runtime.frame(0.0);
    runtime.elements()
}

fn part(elements: &[ElementInfo], name: &str) -> [f32; 4] {
    let key = format!("luau:kylver.osd:osd-{name}");
    elements
        .iter()
        .find(|el| el.key.as_deref() == Some(&key))
        .unwrap_or_else(|| panic!("missing {key}"))
        .rect
}

fn assert_contained(elements: &[ElementInfo], viewport: f32, readout: &str) {
    let [x, y, w, h] = part(elements, "pill");
    assert!(x >= 16.0 && x + w <= viewport - 16.0);
    let children = elements
        .iter()
        .skip_while(|el| el.key.as_deref() != Some("luau:kylver.osd:osd-pill"))
        .skip(1);
    for el in children {
        let [left, top, width, height] = el.rect;
        assert!(
            left >= x && top >= y && left + width <= x + w && top + height <= y + h,
            "outside pill: {:?} {:?} {:?}",
            el.key,
            el.text,
            el.rect
        );
    }
    assert!(part(elements, "progress")[2] >= 28.0);
    let [left, _, width, _] = readout_rect(elements, readout);
    assert!((x + w - left - width - 18.0).abs() < 0.1);
}

fn readout_rect(elements: &[ElementInfo], readout: &str) -> [f32; 4] {
    elements
        .iter()
        .find(|el| el.text.as_deref() == Some(readout))
        .expect("readout leaf")
        .rect
}

#[test]
fn osd_large_type_fits_a_240px_viewport() {
    let event = json!({
        "icon": "night-light", "label": "Night Light", "percent": 6, "progress_text": "2000K"
    });
    let wide = render_osd(1440, 2.5, event.clone());
    let elements = render_osd(240, 2.5, event);
    let natural_width = readout_rect(&wide, "2000K")[2];
    assert!(readout_rect(&elements, "2000K")[2] >= natural_width - 0.1);
    assert!(part(&elements, "percent")[3] > 30.0, "expected large type");
    assert_contained(&elements, 240.0, "2000K");
    let [_, y, _, height] = part(&elements, "label");
    assert!(y + height <= part(&elements, "progress")[1]);
}

#[test]
fn osd_bounds_custom_glyph_and_progress_text() {
    let glyph = "An unexpectedly wide custom icon";
    let readout = "A very long custom progress readout";
    let event = json!({"glyph": glyph, "label": "Output", "percent": 50, "progress_text": readout});
    let elements = render_osd(320, 1.0, event);
    assert_contained(&elements, 320.0, readout);
    for (slot, text) in [("icon", glyph), ("percent", readout)] {
        let [x, _, w, _] = part(&elements, slot);
        let [left, _, width, _] = elements
            .iter()
            .find(|el| el.text.as_deref() == Some(text))
            .expect("text leaf")
            .rect;
        assert!(left >= x && left + width <= x + w);
    }
}

#[test]
fn osd_muted_fits_narrow_and_scaled_without_overlap() {
    let event = json!({
        "icon": "volume",
        "label": "Volume",
        "percent": 100,
        "muted": true,
    });
    let wide = render_osd(1440, 1.0, event.clone());
    let wide_label = readout_rect(&wide, "Muted");
    let wide_saved = readout_rect(&wide, "Saved: 100%");
    assert!(
        wide_label[0] + wide_label[2] < wide_saved[0],
        "wide label {wide_label:?} overlaps saved {wide_saved:?}"
    );
    assert_contained(&wide, 1440.0, "Saved: 100%");

    let narrow = render_osd(240, 1.25, event);
    let [px, py, pw, ph] = part(&narrow, "pill");
    assert!(px >= 16.0 && px + pw <= 224.0, "pill: {px}..{}", px + pw);
    let label = part(&narrow, "label");
    let saved = part(&narrow, "percent");
    assert!(
        label[0] + label[2] <= saved[0] + 0.1,
        "narrow label {label:?} overlaps saved {saved:?}"
    );
    let progress = part(&narrow, "progress");
    assert!(progress[0] >= px && progress[0] + progress[2] <= px + pw);
    assert!(progress[1] >= py && progress[1] + progress[3] <= py + ph);
    assert!(label[1] + label[3] <= progress[1]);
}
