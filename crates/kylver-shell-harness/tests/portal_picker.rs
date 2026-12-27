// SPDX-License-Identifier: MIT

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
        assert!(
            (actual - visible).abs() <= 0.5,
            "clipped {:?}: rect={:?} visible={:?} parent={:?}",
            child.key,
            child.rect,
            child.visible,
            parent.rect
        );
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
        "requester",
        "source-tabs",
        "candidate-scroll",
        "persist-toggle",
        "footer",
    ] {
        assert_inside(element(&elements, name), frame);
    }
    if share != "Share" {
        assert_inside(element(&elements, "selection-summary"), frame);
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
    let check = element(&elements, "card-check:win7");
    assert_inside(check, element(&elements, "card:win7"));
    assert_icon_contrast(&render(&h), check);
    for _ in 0..3 {
        h.press_key(Key::Up);
    }
    assert_card_visible(&mut h, 1);
    let after = h.elements();
    assert_visible_text(&after, "Window: ");
    assert_visible_text(&after, "Terminal 7");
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

fn assert_contrast_min(image: &image::RgbImage, el: &ElementInfo, min_ratio: f32) {
    let [x, y, w, h] = el.rect;
    let pixel = |x, y| {
        let [r, g, b] = image.get_pixel(x, y).0;
        Rgba::from_rgb8(r, g, b)
    };
    let bg_x = (x - 2.0).max(0.0) as u32;
    let bg_y = (y + h / 2.0).min(image.height().saturating_sub(1) as f32) as u32;
    let background = pixel(bg_x, bg_y);
    let mut contrast = 0.0_f32;
    let y_end = ((y + h) as u32).min(image.height());
    let x_end = ((x + w) as u32).min(image.width());
    for row in y.ceil().max(0.0) as u32..y_end {
        for col in x.ceil().max(0.0) as u32..x_end {
            contrast = contrast.max(pixel(col, row).contrast_ratio(background));
        }
    }
    let name = el.text.as_ref().or(el.key.as_ref());
    assert!(
        contrast >= min_ratio,
        "{name:?}: {contrast:.2}:1 < {min_ratio:.1}:1"
    );
}

fn assert_contrast(image: &image::RgbImage, label: &ElementInfo) {
    assert_contrast_min(image, label, 4.5);
}

fn assert_icon_contrast(image: &image::RgbImage, icon: &ElementInfo) {
    assert_contrast_min(image, icon, 3.0);
}

fn assert_picker_labels(h: &HeadlessHarness, share: &str) {
    let elements = h.elements();
    let image = render(h);
    for name in ["title", "requester-label", "requester-id"] {
        assert_contrast(&image, element(&elements, name));
    }
    let summary_text_key = key("footer-summary-text");
    if let Some(summary_text) = elements
        .iter()
        .find(|el| el.key.as_ref() == Some(&summary_text_key) && !el.exiting)
    {
        assert_contrast(&image, summary_text);
    } else {
        assert_contrast(&image, element(&elements, "footer-summary-prefix"));
        assert_contrast(&image, element(&elements, "footer-summary-value"));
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

fn assert_summary_above_share(elements: &[ElementInfo]) {
    let summary = element(elements, "selection-summary");
    let share = element(elements, "share-btn");
    assert!(
        summary.rect[1] + summary.rect[3] <= share.rect[1],
        "selection summary {:?} must sit above Share {:?}",
        summary.rect,
        share.rect
    );
}

fn rect_contains(outer: &[f32; 4], inner: &[f32; 4]) -> bool {
    inner[0] >= outer[0]
        && inner[1] >= outer[1]
        && inner[0] + inner[2] <= outer[0] + outer[2]
        && inner[1] + inner[3] <= outer[1] + outer[3]
}

fn assert_summary_item_contrast(image: &image::RgbImage, elements: &[ElementInfo], id: &str) {
    let item = element(elements, &format!("selection-item:{id}"));
    assert_contrast(image, element(elements, &format!("selection-name:{id}")));
    let dims_key = key(&format!("selection-dims:{id}"));
    if let Some(dims) = elements
        .iter()
        .find(|el| el.key.as_ref() == Some(&dims_key) && !el.exiting)
    {
        assert_contrast(image, dims);
    }
    let remove_btn = element(elements, &format!("selection-remove:{id}"));
    assert_inside(remove_btn, item);
    assert!(
        remove_btn.rect[1] >= item.rect[1] + 2.5
            && remove_btn.rect[1] + remove_btn.rect[3] <= item.rect[1] + item.rect[3] - 2.5,
        "{id}: remove {:?} lacks padding/border clearance inside item {:?}",
        remove_btn.rect,
        item.rect
    );
    let remove_label = elements
        .iter()
        .find(|el| el.text.as_deref() == Some("×") && rect_contains(&remove_btn.rect, &el.rect))
        .expect("remove button glyph");
    assert_contrast(image, remove_label);
}

fn assert_summary_contrast(h: &HeadlessHarness, ids: &[&str]) {
    let elements = h.elements();
    let image = render(h);
    assert_contrast(&image, element(&elements, "selection-summary-title"));
    let clear = elements
        .iter()
        .find(|el| el.text.as_deref() == Some("Clear") && el.visible[3] > 0.0)
        .expect("Clear button label");
    assert_contrast(&image, clear);
    for id in ids {
        assert_summary_item_contrast(&image, &elements, id);
    }
}

fn assert_visible_text(elements: &[ElementInfo], expected: &str) {
    assert!(
        elements
            .iter()
            .any(|el| el.text.as_deref() == Some(expected) && el.visible[3] > 0.0),
        "missing visible text {expected:?}"
    );
}

fn assert_card_offscreen(elements: &[ElementInfo], name: &str) {
    let id = key(name);
    let visible = elements
        .iter()
        .find(|el| el.key.as_ref() == Some(&id) && !el.exiting)
        .is_some_and(|el| el.visible[3] > 0.0);
    assert!(!visible, "{name} should be offscreen");
}

#[test]
fn mixed_selection_summary_stays_visible_and_removes_offscreen_display() {
    let mut h = picker_at((1440.0, 680.0), 1.0);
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

    for theme in ["kylver", "kylver-light"] {
        h.hub()
            .preview_theme_preset(Some(theme))
            .expect("built-in theme");
        h.advance(SETTLE);
        assert_summary_contrast(&h, &["desktop", "win8"]);
    }
    h.hub()
        .preview_theme_preset(Some("kylver"))
        .expect("restore default theme");
    h.advance(SETTLE);

    let elements = h.elements();
    assert_card_offscreen(&elements, "card:desktop");
    assert_card_offscreen(&elements, "card:win8");
    assert_summary_above_share(&elements);
    let summary = element(&elements, "selection-summary");
    let desktop_item = element(&elements, "selection-item:desktop");
    let win8_item = element(&elements, "selection-item:win8");
    assert_inside(desktop_item, summary);
    assert_inside(element(&elements, "selection-name:desktop"), summary);
    assert_inside(element(&elements, "selection-remove:desktop"), desktop_item);
    assert_inside(win8_item, summary);
    assert_inside(element(&elements, "selection-name:win8"), summary);
    assert_inside(element(&elements, "selection-remove:win8"), win8_item);
    assert_visible_text(&elements, "Selected: 1 display, 1 window");
    check_actions(&elements, "Share (2)");

    assert!(h.click_key(&key("selection-remove:desktop")));
    h.advance(SETTLE);
    let updated = h.elements();
    let updated_summary = element(&updated, "selection-summary");
    assert!(
        !updated
            .iter()
            .any(|el| { el.key.as_deref() == Some(&key("selection-item:desktop")) && !el.exiting })
    );
    assert_inside(element(&updated, "selection-name:win8"), updated_summary);
    assert_visible_text(&updated, "Window: ");
    assert_visible_text(&updated, "Terminal 8");
    check_actions(&updated, "Share");

    assert!(h.click_key(&key("share-btn")));
    let result = reply.try_recv().expect("reply").expect("confirmed");
    assert_eq!(result, (true, r#"["win8"]"#.into(), false));
}

#[test]
fn summary_names_every_display_and_scrolls_removable_windows() {
    let mut h = picker();
    let mut reply = h.hub().portal_picker().enqueue_test_request(request(true));
    h.trigger_event("portal.changed", json!({}));
    h.advance(SETTLE);
    assert!(h.click_key(&key("card:desktop")));
    assert!(h.click_key(&key("card:second")));
    assert!(h.click_key(&key("source-tabs-window")));
    h.advance(SETTLE);
    for win in ["win1", "win2", "win3", "win4"] {
        assert!(h.click_key(&key(&format!("card:{win}"))));
    }
    h.advance(SETTLE);

    let elements = h.elements();
    let summary = element(&elements, "selection-summary");
    assert_summary_above_share(&elements);
    for id in ["desktop", "second"] {
        let item = element(&elements, &format!("selection-item:{id}"));
        assert_inside(item, summary);
        assert_inside(element(&elements, &format!("selection-name:{id}")), summary);
        assert_inside(element(&elements, &format!("selection-remove:{id}")), item);
    }
    let win_scroll = element(&elements, "selection-windows-scroll");
    assert_inside(win_scroll, summary);

    let [sx, sy, _, _] = win_scroll.rect;
    h.scroll_point(sx + 20.0, sy + 20.0, 0.0, -400.0);
    h.advance(SETTLE);
    let scrolled = h.elements();
    let scrolled_scroll = element(&scrolled, "selection-windows-scroll");
    let win4_item = element(&scrolled, "selection-item:win4");
    let win4_remove = element(&scrolled, "selection-remove:win4");
    assert_inside(win4_item, scrolled_scroll);
    assert_inside(element(&scrolled, "selection-name:win4"), scrolled_scroll);
    assert_inside(win4_remove, win4_item);
    assert_inside(win4_remove, scrolled_scroll);

    assert!(h.click_key(&key("selection-remove:win4")));
    h.advance(SETTLE);
    assert!(
        !h.elements()
            .iter()
            .any(|el| { el.key.as_deref() == Some(&key("selection-item:win4")) && !el.exiting })
    );
    assert!(h.click_key(&key("share-btn")));
    let result = reply.try_recv().expect("reply").expect("confirmed");
    assert_eq!(
        result,
        (
            true,
            r#"["desktop","second","win1","win2","win3"]"#.into(),
            false
        )
    );
}

#[test]
fn narrow_summary_budgets_wrapped_display_names_above_footer() {
    let mut h = picker_at((480.0, 720.0), 1.0);
    h.hub().set_text_size(15.0).expect("larger text");
    let long_a = "Primary Studio Reference Ultrawide Display Left";
    let long_b = "Secondary Vertical Coding Reference Display Right";
    let req: PortalPickerRequest = serde_json::from_value(json!({
        "request_id": "wrapped",
        "app_id": "offline.test",
        "multiple": true,
        "allow_monitors": true,
        "allow_windows": true,
        "allow_persist": true,
        "cursor_mode": 1,
        "candidates": [
            {"id": "mon_a", "kind": "monitor", "title": long_a, "width": 5120, "height": 2160},
            {"id": "mon_b", "kind": "monitor", "title": long_b, "width": 2560, "height": 1440},
            {"id": "win1", "kind": "window", "title": "Terminal 1"},
            {"id": "win2", "kind": "window", "title": "Terminal 2"}
        ]
    }))
    .expect("wrapped request");
    h.trigger_event("portal.changed", json!(req));
    h.advance(SETTLE);
    assert!(h.click_key(&key("card:mon_a")));
    assert!(h.click_key(&key("card:mon_b")));
    assert!(h.click_key(&key("source-tabs-window")));
    assert!(h.click_key(&key("card:win1")));
    assert!(h.click_key(&key("card:win2")));
    assert_narrow_layout(&mut h, "Share (4)");

    let elements = h.elements();
    let summary = element(&elements, "selection-summary");
    assert_summary_above_share(&elements);
    for (id, title) in [("mon_a", long_a), ("mon_b", long_b)] {
        let item = element(&elements, &format!("selection-item:{id}"));
        assert_inside(item, summary);
        assert_inside(element(&elements, &format!("selection-name:{id}")), item);
        assert_inside(element(&elements, &format!("selection-dims:{id}")), item);
        assert_inside(element(&elements, &format!("selection-remove:{id}")), item);
        assert_visible_text(&elements, title);
    }

    for theme in ["kylver", "kylver-light"] {
        h.hub()
            .preview_theme_preset(Some(theme))
            .expect("built-in theme");
        h.advance(SETTLE);
        assert_summary_contrast(&h, &["mon_a", "mon_b"]);
    }
}

fn synthetic_long_requester_request() -> PortalPickerRequest {
    serde_json::from_value(json!({
        "request_id": "synthetic-658",
        "app_id": "org.example.VideoConference.ExtendedDesktopSharingPreview",
        "multiple": false,
        "allow_monitors": true,
        "allow_windows": true,
        "allow_persist": true,
        "cursor_mode": 1,
        "candidates": [
            {"id": "desktop", "kind": "monitor", "title": "Desktop"},
            {"id": "side", "kind": "monitor", "title": "Side display"},
            {"id": "win1", "kind": "window", "title": "Project Notes", "app_id": "org.example.Notes"}
        ]
    }))
    .expect("synthetic long requester request")
}

fn is_rune_default_focus_blue([r, g, b]: [u8; 3]) -> bool {
    r.abs_diff(0x15) <= 2 && g.abs_diff(0x57) <= 2 && b.abs_diff(0x9a) <= 2
}

fn assert_no_rune_default_focus_blue(image: &image::RgbImage, tag: &str) {
    let hits = image
        .pixels()
        .filter(|px| is_rune_default_focus_blue(px.0))
        .count();
    assert_eq!(
        hits, 0,
        "{tag}: found {hits} stray #15579a focus-ring pixels"
    );
}

fn maybe_save_capture(image: &image::RgbImage, frame: &ElementInfo, tag: &str) {
    let Ok(dir) = std::env::var("KYLVER_CAPTURE_658") else {
        return;
    };
    std::fs::create_dir_all(&dir).expect("create capture dir");
    let pad = 16_u32;
    let x0 = (frame.rect[0].floor().max(0.0) as u32).saturating_sub(pad);
    let y0 = (frame.rect[1].floor().max(0.0) as u32).saturating_sub(pad);
    let x1 = ((frame.rect[0] + frame.rect[2]).ceil().max(0.0) as u32 + pad).min(image.width());
    let y1 = ((frame.rect[1] + frame.rect[3]).ceil().max(0.0) as u32 + pad).min(image.height());
    let crop = image::imageops::crop_imm(image, x0, y0, x1 - x0, y1 - y0).to_image();
    crop.save(std::path::Path::new(&dir).join(format!("{tag}.png")))
        .expect("save capture png");
}

fn assert_border_contrast(
    image: &image::RgbImage,
    card: &ElementInfo,
    backdrop_px: (u32, u32),
    tag: &str,
) {
    let pixel = |x: u32, y: u32| {
        let [r, g, b] = image.get_pixel(x, y).0;
        Rgba::from_rgb8(r, g, b)
    };
    let bg = pixel(backdrop_px.0, backdrop_px.1);
    let bx = (card.rect[0] + card.rect[2] * 0.5) as u32;
    let by_top = card.rect[1].floor() as u32;
    let mut best = 0.0_f32;
    for dy in 0..3 {
        let y = (by_top + dy).min(image.height().saturating_sub(1));
        best = best.max(pixel(bx, y).contrast_ratio(bg));
    }
    assert!(best >= 3.0, "{tag}: border contrast {best:.2}:1 < 3.0:1");
}

struct LongRequesterCase<'a> {
    tag: &'a str,
    viewport: (f32, f32),
    theme_toml: &'a str,
    font_family: &'a str,
    expect_square: bool,
    windows_tab: bool,
    expect_wrap: bool,
}

const LONG_REQUESTER_ID: &str = "org.example.VideoConference.ExtendedDesktopSharingPreview";

const LONG_REQUESTER_CASES: &[LongRequesterCase<'static>] = &[
    LongRequesterCase {
        tag: "rounded-inter",
        viewport: (1440.0, 900.0),
        theme_toml: "preset = \"kylver\"\nroundness = 1.0\n[typography]\nsans = \"Inter\"\nmono = \"Inter\"\nbase_size = 12.0\n[motion]\nanimations_enabled = false\n",
        font_family: "Inter",
        expect_square: false,
        windows_tab: false,
        expect_wrap: false,
    },
    LongRequesterCase {
        tag: "square-firacode",
        viewport: (1440.0, 900.0),
        theme_toml: "preset = \"kylver\"\nroundness = 0.0\n[typography]\nsans = \"FiraCode Nerd Font Propo\"\nmono = \"FiraCode Nerd Font Propo\"\nbase_size = 12.0\n[motion]\nanimations_enabled = false\n",
        font_family: "FiraCode Nerd Font Propo",
        expect_square: true,
        windows_tab: false,
        expect_wrap: false,
    },
    LongRequesterCase {
        tag: "windows-tab",
        viewport: (1440.0, 900.0),
        theme_toml: "preset = \"kylver\"\nroundness = 1.0\n[typography]\nsans = \"Inter\"\nmono = \"Inter\"\nbase_size = 12.0\n[motion]\nanimations_enabled = false\n",
        font_family: "Inter",
        expect_square: false,
        windows_tab: true,
        expect_wrap: false,
    },
    LongRequesterCase {
        tag: "light-rounded",
        viewport: (1440.0, 900.0),
        theme_toml: "preset = \"kylver-light\"\nroundness = 1.0\n[typography]\nsans = \"Inter\"\nmono = \"Inter\"\nbase_size = 12.0\n[motion]\nanimations_enabled = false\n",
        font_family: "Inter",
        expect_square: false,
        windows_tab: false,
        expect_wrap: false,
    },
    LongRequesterCase {
        tag: "narrow-scaled-wrapped",
        viewport: (360.0, 640.0),
        theme_toml: "preset = \"kylver\"\nroundness = 1.0\n[typography]\nsans = \"Inter\"\nmono = \"Inter\"\nbase_size = 15.0\n[motion]\nanimations_enabled = false\n",
        font_family: "Inter",
        expect_square: false,
        windows_tab: false,
        expect_wrap: true,
    },
];

fn assert_case_layout_and_copy(
    elements: &[ElementInfo],
    frame: &ElementInfo,
    case: &LongRequesterCase<'_>,
) {
    for name in [
        "header",
        "title",
        "requester",
        "requester-label",
        "requester-id",
        "source-tabs",
        "candidate-scroll",
        "persist-toggle",
        "footer",
        "footer-summary",
    ] {
        assert_inside(element(elements, name), frame);
    }
    let title = element(elements, "title");
    let requester_id = element(elements, "requester-id");
    assert_visible_text(elements, "Share your screen");
    assert_visible_text(elements, "Requested by");
    assert_visible_text(elements, LONG_REQUESTER_ID);
    assert!(
        title.rect[1] + title.rect[3] <= requester_id.rect[1],
        "{}: title overlaps requester id",
        case.tag
    );
    if case.expect_wrap {
        assert!(
            requester_id.rect[3] >= 30.0,
            "{}: expected wrapped multi-line requester id, got height {}",
            case.tag,
            requester_id.rect[3]
        );
    }
}

fn color_dist(a: [u8; 3], b: [u8; 3]) -> u32 {
    a.into_iter()
        .zip(b)
        .map(|(x, y)| u32::from(x.abs_diff(y)))
        .sum()
}

fn assert_bar_span_unclipped(
    image: &image::RgbImage,
    bar_rect: [f32; 4],
    accent: [u8; 3],
    case: &LongRequesterCase<'_>,
) {
    let inset = if case.expect_square { 0 } else { 1 };
    let y0 = bar_rect[1].round() as u32;
    let y1 = y0 + 1;
    let x_start = bar_rect[0].ceil() as u32 + inset;
    let x_end = (bar_rect[0] + bar_rect[2]).floor() as u32 - inset;
    for x in x_start..x_end {
        let p0 = image.get_pixel(x, y0).0;
        let p1 = image.get_pixel(x, y1).0;
        let below = image.get_pixel(x, y1 + 1).0;
        assert!(
            color_dist(p0, accent) <= 8
                && color_dist(p1, accent) <= 8
                && color_dist(below, accent) >= 60,
            "{}: active tab bar mismatch at x={x} (y0={p0:?}, y1={p1:?}, below={below:?}, expected {accent:?})",
            case.tag
        );
    }
}

fn assert_tab_track_and_seam_corners(
    image: &image::RgbImage,
    tabs: [f32; 4],
    active: [f32; 4],
    case: &LongRequesterCase<'_>,
) {
    let top_inset = active[1] - tabs[1];
    let bottom_inset = (tabs[1] + tabs[3]) - (active[1] + active[3]);
    let outer_inset = if case.windows_tab {
        (tabs[0] + tabs[2]) - (active[0] + active[2])
    } else {
        active[0] - tabs[0]
    };
    assert!(
        (top_inset - 3.0).abs() <= 0.5
            && (bottom_inset - 3.0).abs() <= 0.5
            && (outer_inset - 3.0).abs() <= 0.5,
        "{}: expected 3px tab track inset, got top={top_inset} bottom={bottom_inset} outer={outer_inset}",
        case.tag
    );

    let seam_x = if case.windows_tab {
        active[0].floor() as u32
    } else {
        (active[0] + active[2]).floor() as u32 - 1
    };
    let top_y = active[1].floor() as u32;
    let fill_px = image
        .get_pixel((active[0] + active[2] * 0.5) as u32, top_y + 4)
        .0;
    let track_px = image.get_pixel(seam_x, top_y.saturating_sub(1)).0;
    let corner_px = image.get_pixel(seam_x, top_y).0;
    if case.expect_square {
        assert!(
            color_dist(corner_px, fill_px) <= 8,
            "{}: square active tab seam corner {corner_px:?} != fill {fill_px:?}",
            case.tag
        );
    } else {
        assert!(
            color_dist(corner_px, track_px) <= 8,
            "{}: rounded active tab seam corner {corner_px:?} != track {track_px:?}",
            case.tag
        );
    }
}

fn assert_active_tab_accent_bar(
    image: &image::RgbImage,
    elements: &[ElementInfo],
    case: &LongRequesterCase<'_>,
) {
    let tab_kind = if case.windows_tab {
        "window"
    } else {
        "monitor"
    };
    let tabs = element(elements, "source-tabs");
    let active = element(elements, &format!("source-tabs-{tab_kind}"));
    let bar = element(elements, &format!("source-tabs-bar-{tab_kind}"));
    assert_inside(active, tabs);
    assert_inside(bar, active);
    assert_tab_track_and_seam_corners(image, tabs.rect, active.rect, case);
    let expected_bar_inset = if case.expect_square { 0.0 } else { 3.0 };
    let left_inset = bar.rect[0] - active.rect[0];
    let right_inset = (active.rect[0] + active.rect[2]) - (bar.rect[0] + bar.rect[2]);
    assert!(
        (left_inset - expected_bar_inset).abs() <= 0.5
            && (right_inset - expected_bar_inset).abs() <= 0.5,
        "{}: active tab bar inset mismatch left={left_inset} right={right_inset} expected={expected_bar_inset}",
        case.tag
    );
    assert!(
        (bar.rect[3] - 2.0).abs() <= 0.5,
        "{}: active tab bar height {:?} != 2.0",
        case.tag,
        bar.rect[3]
    );
    let y0 = bar.rect[1].round() as u32;
    let mid_x = (bar.rect[0] + bar.rect[2] * 0.5) as u32;
    let accent = image.get_pixel(mid_x, y0).0;
    let above_bg = image.get_pixel(mid_x, y0.saturating_sub(6)).0;
    assert!(
        color_dist(accent, above_bg) >= 60,
        "{}: active tab bar {accent:?} lacks contrast against {above_bg:?}",
        case.tag
    );
    assert_bar_span_unclipped(image, bar.rect, accent, case);
}

fn assert_case_contrast_and_shape(
    image: &image::RgbImage,
    elements: &[ElementInfo],
    (frame, check): (&ElementInfo, &ElementInfo),
    case: &LongRequesterCase<'_>,
) {
    assert_no_rune_default_focus_blue(image, case.tag);
    assert_active_tab_accent_bar(image, elements, case);
    for name in [
        "title",
        "requester-label",
        "requester-id",
        "footer-summary-prefix",
        "footer-summary-value",
        "source-tabs-label-monitor",
        "source-tabs-label-window",
    ] {
        assert_contrast(image, element(elements, name));
    }
    assert_icon_contrast(image, element(elements, "header-icon"));
    assert_icon_contrast(image, check);
    for label in check_actions(elements, "Share") {
        assert_contrast(image, label);
    }
    let body_el = element(elements, "body");
    let bg_px = (
        (body_el.rect[0] + 6.0) as u32,
        (body_el.rect[1] + 6.0) as u32,
    );
    assert_border_contrast(
        image,
        element(elements, "cancel-btn"),
        bg_px,
        &format!("{} cancel", case.tag),
    );
    if !case.windows_tab {
        assert_border_contrast(
            image,
            element(elements, "card:side"),
            bg_px,
            &format!("{} unselected card", case.tag),
        );
    }
    if case.expect_square {
        assert_square_modal_corner(image, frame, case.tag);
    }
}

fn assert_square_modal_corner(image: &image::RgbImage, frame: &ElementInfo, tag: &str) {
    let outer_x = (frame.rect[0].floor() as u32).saturating_sub(2);
    let outer_y = (frame.rect[1].floor() as u32).saturating_sub(2);
    let corner_x = frame.rect[0].ceil() as u32 + 1;
    let corner_y = frame.rect[1].ceil() as u32 + 1;
    assert_ne!(
        image.get_pixel(corner_x, corner_y).0,
        image.get_pixel(outer_x, outer_y).0,
        "{tag}: square modal top-left corner pixel must be filled (r = 0.0)"
    );
}

fn verify_long_requester_case(case: &LongRequesterCase<'_>) {
    let mut h = HeadlessHarness::new(HarnessConfig {
        viewport_size: case.viewport,
        scale: 1.0,
        extensions_dir: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/../../extensions").into()),
        embedded_fonts: case.font_family == "Inter",
        open_modal: Some("kylver.portal-picker".into()),
        ..HarnessConfig::default()
    })
    .expect("offline picker");
    h.hub()
        .apply_theme_toml(case.theme_toml)
        .expect("apply theme toml");
    h.set_font_families(case.font_family, case.font_family);
    h.trigger_event("portal.changed", json!(synthetic_long_requester_request()));
    h.advance(SETTLE);

    if case.windows_tab {
        h.press_key(Key::Tab);
        h.advance(SETTLE);
        assert!(h.click_key(&key("card:win1")));
    } else {
        h.press_key(Key::Text(" ".into()));
    }
    h.advance(SETTLE);

    let elements = h.elements();
    let frame = elements
        .iter()
        .find(|el| el.key.as_deref() == Some("luau-modal-card:kylver.portal-picker"))
        .expect("modal frame");
    let image = render(&h);
    maybe_save_capture(&image, frame, case.tag);
    assert_case_layout_and_copy(&elements, frame, case);

    let (selected_id, expected_prefix, expected_value) = if case.windows_tab {
        ("win1", "Window: ", "Project Notes")
    } else {
        ("desktop", "Entire screen: ", "Desktop")
    };
    let check = element(&elements, &format!("card-check:{selected_id}"));
    assert_inside(check, element(&elements, &format!("card:{selected_id}")));
    assert_visible_text(&elements, expected_prefix);
    assert_visible_text(&elements, expected_value);
    assert_case_contrast_and_shape(&image, &elements, (frame, check), case);
}

#[test]
fn long_requester_id_stays_separate_wraps_and_passes_shape_and_contrast() {
    for case in LONG_REQUESTER_CASES {
        verify_long_requester_case(case);
    }
}

#[test]
fn check_badge_does_not_shift_when_keyboard_focus_moves() {
    let mut h = picker();
    h.trigger_event("portal.changed", json!(request(false)));
    h.advance(SETTLE);
    h.press_key(Key::Text(" ".into()));
    h.advance(SETTLE);
    let focused_els = h.elements();
    let card_focused = element(&focused_els, "card:desktop").rect;
    let check_focused = element(&focused_els, "card-check:desktop").rect;

    h.press_key(Key::Right);
    h.advance(SETTLE);
    let unfocused_els = h.elements();
    let card_unfocused = element(&unfocused_els, "card:desktop").rect;
    let check_unfocused = element(&unfocused_els, "card-check:desktop").rect;

    let dx_focused = check_focused[0] - card_focused[0];
    let dx_unfocused = check_unfocused[0] - card_unfocused[0];
    assert!(
        (dx_focused - dx_unfocused).abs() <= 0.1,
        "check badge shifted horizontally on focus change: focused={dx_focused} (card={card_focused:?}, check={check_focused:?}), unfocused={dx_unfocused} (card={card_unfocused:?}, check={check_unfocused:?})"
    );
}
