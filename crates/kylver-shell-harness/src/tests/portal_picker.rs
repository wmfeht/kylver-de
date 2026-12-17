// SPDX-License-Identifier: MIT

//! Measure the inactive source tab while the pointer is still down, before selection changes.

use std::time::Duration;

use kylver_tokens::Rgba;
use serde_json::json;

use super::{HarnessConfig, HeadlessHarness};

fn narrow_picker(theme: &str, scale: f32) -> HeadlessHarness {
    let request = json!({
        "request_id": "synthetic",
        "candidates": [
            {"kind": "monitor", "id": "desktop", "title": "Desktop"},
            {"kind": "window", "id": "window", "title": "Terminal"}
        ]
    });
    let mut h = HeadlessHarness::new(HarnessConfig {
        viewport_size: (480.0, 720.0),
        scale,
        theme_preset: Some(theme.into()),
        extensions_dir: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions").into()),
        embedded_fonts: true,
        open_modal: Some("kylver.portal-picker".into()),
        trigger_events: vec![("portal.changed".into(), request)],
        ..HarnessConfig::default()
    })
    .expect("offline portal picker");
    h.advance(Duration::from_millis(600));
    h
}

fn window_tab_contrast(h: &HeadlessHarness) -> f32 {
    let [x, y, w, height] = h
        .elements()
        .iter()
        .find(|el| el.text.as_deref() == Some("Windows (1)"))
        .expect("window tab label")
        .rect
        .map(|v| v * h.scale);
    let (image, _) = h.render_software_rgba().expect("render tab");
    let pixel = |x, y| {
        let [r, g, b, _] = image.get_pixel(x, y).0;
        Rgba::from_rgb8(r, g, b)
    };
    let bg = pixel((x - 3.0 * h.scale) as u32, (y + height / 2.0) as u32);
    let mut contrast = 1.0_f32;
    for row in y.ceil() as u32..(y + height) as u32 {
        for col in x.ceil() as u32..(x + w) as u32 {
            contrast = contrast.max(pixel(col, row).contrast_ratio(bg));
        }
    }
    contrast
}

#[test]
fn inactive_portal_tab_stays_readable_on_hover_and_press() {
    for (theme, scale) in [
        ("kylver", 1.0),
        ("kylver", 2.0),
        ("kylver-light", 1.0),
        ("kylver-light", 2.0),
    ] {
        let mut h = narrow_picker(theme, scale);
        let (x, y) = h
            .runtime
            .find("luau:kylver.portal-picker:portal-source-tabs-window")
            .expect("inactive tab");
        h.runtime.pointer_move(x, y);
        h.advance(Duration::from_millis(400));
        let hover = window_tab_contrast(&h);
        h.runtime.pointer_down(x, y);
        h.advance(Duration::from_millis(400));
        let press = window_tab_contrast(&h);
        assert!(
            hover >= 4.5 && press >= 4.5,
            "{theme} {scale}x: hover {hover}:1, press {press}:1"
        );
    }
}
