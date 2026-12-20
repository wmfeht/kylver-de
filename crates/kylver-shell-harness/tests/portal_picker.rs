// SPDX-License-Identifier: MIT

//! End-to-end picker checks with synthetic sources and the offline portal reply channel.

use kylver_services::portal_picker::PortalPickerRequest;
use kylver_shell_harness::{HarnessConfig, HeadlessHarness};
use kylver_tokens::Rgba;
use rune::{ElementInfo, Key};
use serde_json::json;
use std::time::Duration;

// Let the modal resize and native scroll animations finish on the virtual clock.
const SETTLE: Duration = Duration::from_millis(600);

fn picker() -> HeadlessHarness {
    picker_at((1440.0, 900.0), 1.0)
}

fn picker_at(viewport_size: (f32, f32), scale: f32) -> HeadlessHarness {
    HeadlessHarness::new(HarnessConfig {
        viewport_size,
        scale,
        extensions_dir: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions").into()),
        embedded_fonts: true,
        open_modal: Some("kylver.portal-picker".into()),
        ..HarnessConfig::default()
    })
    .expect("offline picker")
}

fn request(multiple: bool) -> PortalPickerRequest {
    let mut candidates = vec![
        json!({"id": "desktop", "kind": "monitor", "title": "Desktop"}),
        json!({"id": "second", "kind": "monitor", "title": "Side display"}),
    ];
    candidates.extend((1..=8).map(
        |i| json!({"id": format!("win{i}"), "kind": "window", "title": format!("Terminal {i}")}),
    ));
    serde_json::from_value(json!({
        "request_id": "synthetic", "app_id": "offline.test", "multiple": multiple,
        "allow_monitors": true, "allow_windows": true, "allow_persist": true,
        "cursor_mode": 1, "candidates": candidates,
    }))
    .expect("synthetic request")
}

fn key(name: &str) -> String {
    format!("luau:kylver.portal-picker:portal-{name}")
}

fn element<'a>(elements: &'a [ElementInfo], name: &str) -> &'a ElementInfo {
    let id = key(name);
    elements
        .iter()
        .find(|el| el.key.as_ref() == Some(&id) && !el.exiting)
        .unwrap_or_else(|| panic!("missing {id}"))
}

fn assert_inside(child: &ElementInfo, parent: &ElementInfo) {
    let [x, y, w, h] = child.rect;
    let [left, top, width, height] = parent.rect;
    assert!(w > 0.0 && h > 0.0);
    // Rune snaps the clip boundary to the nearest pixel.
    for (actual, visible) in child.rect.into_iter().zip(child.visible) {
        assert!((actual - visible).abs() <= 0.5, "clipped {:?}", child.key);
    }
    assert!(
        x >= left && y >= top && x + w <= left + width && y + h <= top + height,
        "{:?} {:?} outside {:?}",
        child.key,
        child.rect,
        parent.rect
    );
}

fn assert_card_visible(h: &mut HeadlessHarness, index: usize) {
    h.advance(SETTLE);
    let elements = h.elements();
    let card = element(&elements, &format!("card:win{index}"));
    assert_inside(card, element(&elements, "candidate-scroll"));
}

fn assert_narrow_layout(h: &mut HeadlessHarness, share: &str) {
    h.advance(SETTLE);
    let elements = h.elements();
    let frame = elements
        .iter()
        .find(|el| el.key.as_deref() == Some("luau-modal-card:kylver.portal-picker"))
        .expect("modal frame");
    assert!(frame.rect[2] <= 432.0);
    for name in [
        "header",
        "source-tabs",
        "candidate-scroll",
        "persist-toggle",
        "footer",
    ] {
        assert_inside(element(&elements, name), frame);
    }
    check_actions(&elements, share);
}

#[test]
fn narrow_picker_keeps_both_actions_inside_the_modal_at_both_scales() {
    for scale in [1.0, 2.0] {
        let mut h = picker_at((480.0, 720.0), scale);
        h.hub().set_text_size(15.0).expect("larger text");
        h.trigger_event("portal.changed", json!(request(true)));
        assert_narrow_layout(&mut h, "Share");
        h.press_key(Key::Text(" ".into()));
        h.press_key(Key::Tab);
        h.press_key(Key::Text(" ".into()));
        assert_narrow_layout(&mut h, "Share (2)");
        assert_card_visible(&mut h, 2);
    }
}

#[test]
fn switching_tabs_drops_single_selection_before_enter_or_share() {
    let mut h = picker();
    let mut reply = h.hub().portal_picker().enqueue_test_request(request(false));
    h.trigger_event("portal.changed", json!({}));
    h.advance(SETTLE);
    assert!(h.click_key(&key("card:desktop")));
    assert!(h.click_key(&key("source-tabs-window")));
    assert_card_visible(&mut h, 1);
    h.press_key(Key::Enter);
    assert!(reply.try_recv().is_err(), "Enter shared a hidden monitor");
    assert!(h.click_key(&key("share-btn")));
    assert!(reply.try_recv().is_err(), "Share sent a hidden monitor");
    assert!(h.click_key(&key("card:win1")));
    assert!(h.click_key(&key("share-btn")));
    let result = reply.try_recv().expect("reply").expect("confirmed");
    assert_eq!(result, (true, r#"["win1"]"#.into(), false));
}

#[test]
fn refreshing_the_request_cannot_leave_a_removed_source_selected() {
    let mut h = picker();
    let mut req = request(false);
    let mut reply = h.hub().portal_picker().enqueue_test_request(req.clone());
    h.trigger_event("portal.changed", json!(req));
    h.press_key(Key::Text(" ".into()));
    req.candidates.remove(0);
    h.trigger_event("portal.changed", json!(req));
    h.press_key(Key::Enter);
    assert!(reply.try_recv().is_err(), "shared a removed source");
    h.press_key(Key::Text(" ".into()));
    h.press_key(Key::Enter);
    let result = reply.try_recv().expect("reply").expect("confirmed");
    assert_eq!(result, (true, r#"["second"]"#.into(), false));
}

#[test]
fn arrows_reveal_each_row_and_share_the_checked_window() {
    let mut h = picker();
    let mut reply = h.hub().portal_picker().enqueue_test_request(request(false));
    h.trigger_event("portal.changed", json!({}));
    h.press_key(Key::Tab);
    h.advance(SETTLE);
    for index in [3, 5, 7] {
        h.press_key(Key::Down);
        assert_card_visible(&mut h, index);
    }
    h.press_key(Key::Text(" ".into()));
    h.advance(SETTLE);
    let elements = h.elements();
    let check = elements
        .iter()
        .find(|el| el.text.as_deref() == Some("✓"))
        .expect("selection checkmark");
    assert_inside(check, element(&elements, "card:win7"));
    assert_contrast(&render(&h), check);
    for _ in 0..3 {
        h.press_key(Key::Up);
    }
    assert_card_visible(&mut h, 1);
    assert!(h.elements().iter().any(|el| {
        el.text.as_deref() == Some("Selected window: Terminal 7") && el.visible[3] > 0.0
    }));
    assert!(h.click_key(&key("share-btn")));
    let result = reply.try_recv().expect("reply").expect("confirmed");
    assert_eq!(result, (true, r#"["win7"]"#.into(), false));
}

#[test]
fn wheel_browsing_and_arrow_navigation_preserve_deliberate_multi_selection() {
    let mut h = picker();
    let mut reply = h.hub().portal_picker().enqueue_test_request(request(true));
    h.trigger_event("portal.changed", json!({}));
    h.press_key(Key::Text(" ".into()));
    h.press_key(Key::Tab);
    h.advance(SETTLE);
    let [x, y, _, _] = element(&h.elements(), "candidate-scroll").rect;
    h.scroll_point(x + 40.0, y + 40.0, 0.0, -1000.0);
    assert_card_visible(&mut h, 8);
    assert!(h.click_key(&key("card:win8")));
    for index in [6, 4, 2] {
        h.press_key(Key::Up);
        assert_card_visible(&mut h, index);
    }
    assert_picker_labels(&h, "Share (2)");
    h.press_key(Key::Enter);
    let result = reply.try_recv().expect("reply").expect("confirmed");
    assert_eq!(result, (true, r#"["desktop","win8"]"#.into(), false));
}

fn assert_contrast(image: &image::RgbImage, label: &ElementInfo) {
    let [x, y, w, h] = label.rect;
    let pixel = |x, y| {
        let [r, g, b] = image.get_pixel(x, y).0;
        Rgba::from_rgb8(r, g, b)
    };
    let background = pixel((x - 2.0) as u32, (y + h / 2.0) as u32);
    let mut contrast = 0.0_f32;
    for row in y.ceil() as u32..(y + h) as u32 {
        for col in x.ceil() as u32..(x + w) as u32 {
            contrast = contrast.max(pixel(col, row).contrast_ratio(background));
        }
    }
    let name = label.text.as_ref().or(label.key.as_ref());
    assert!(contrast >= 4.5, "{name:?}: {contrast}:1");
}

fn assert_picker_labels(h: &HeadlessHarness, share: &str) {
    let elements = h.elements();
    let image = render(h);
    for name in ["title", "subtitle", "footer-hint"] {
        assert_contrast(&image, element(&elements, name));
    }
    for caption in ["Monitors (2)", "Windows (8)", "Remember this selection"] {
        let label = elements
            .iter()
            .find(|el| el.text.as_deref() == Some(caption))
            .expect("picker label");
        assert_contrast(&image, label);
    }
    for label in check_actions(&elements, share) {
        assert_contrast(&image, label);
    }
}

fn check_actions<'a>(elements: &'a [ElementInfo], share: &str) -> [&'a ElementInfo; 2] {
    [("cancel-btn", "Cancel"), ("share-btn", share)].map(|(name, caption)| {
        let button = element(elements, name);
        assert_inside(button, element(elements, "footer"));
        let label = elements
            .iter()
            .find(|el| el.text.as_deref() == Some(caption))
            .expect("button label");
        assert_inside(label, button);
        let center = |el: &ElementInfo| el.rect[0] + el.rect[2] / 2.0;
        assert!((center(label) - center(button)).abs() <= 0.5);
        label
    })
}

fn render(h: &HeadlessHarness) -> image::RgbImage {
    image::load_from_memory(&h.render_software_png().expect("render picker"))
        .expect("decode picker")
        .to_rgb8()
}

#[test]
fn footer_fits_with_readable_disabled_and_enabled_actions() {
    let mut h = picker();
    h.trigger_event("portal.changed", json!(request(false)));
    for theme in ["kylver", "kylver-light"] {
        h.hub()
            .preview_theme_preset(Some(theme))
            .expect("built-in theme");
        h.advance(SETTLE);
        assert_picker_labels(&h, "Share");
        h.press_key(Key::Text(" ".into()));
        h.advance(SETTLE);
        assert_picker_labels(&h, "Share");
        h.press_key(Key::Text(" ".into()));
    }
}

fn assert_card_labels(h: &HeadlessHarness) {
    let elements = h.elements();
    let image = render(h);
    for window in ["win1", "win2"] {
        for label in ["title", "subtitle"] {
            assert_contrast(
                &image,
                element(&elements, &format!("card-{label}:{window}")),
            );
        }
    }
}

#[test]
fn card_labels_are_readable_with_and_without_focus_and_selection() {
    let mut h = picker();
    h.trigger_event("portal.changed", json!(request(false)));
    for theme in ["kylver", "kylver-light"] {
        h.hub()
            .preview_theme_preset(Some(theme))
            .expect("built-in theme");
        h.press_key(Key::Tab);
        h.advance(SETTLE);
        assert_card_labels(&h);
        h.press_key(Key::Text(" ".into()));
        h.advance(SETTLE);
        assert_card_labels(&h);
        h.press_key(Key::Right);
        h.advance(SETTLE);
        assert_card_labels(&h);
        h.press_key(Key::Tab);
    }
}
