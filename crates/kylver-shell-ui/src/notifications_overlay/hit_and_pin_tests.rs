// SPDX-License-Identifier: MIT

use std::sync::{Arc, mpsc};

use kylver_services::notifications::{
    IncomingNotification, NotificationAnchor, NotificationUrgency,
};
use kylver_shell_core::{
    ComponentPanelDriver, NOTIFICATION_TOAST_SURFACE_ID, PanelDriver, ShellAction, ShellDispatcher,
    SurfaceContext,
};
use rune::{Key, KeyEvent, PointerButton};

use super::*;

fn mount_driver(
    hub: &ServiceHub,
    size: (f32, f32),
) -> (ComponentPanelDriver, mpsc::Receiver<ShellAction>) {
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let ctx = SurfaceContext::new(
        NOTIFICATION_TOAST_SURFACE_ID,
        Arc::new(hub.snapshot()),
        None,
        size,
        1.0,
        true,
    );
    let mut driver = ComponentPanelDriver::new(
        Box::new(NotificationToastSurface::new(hub.clone())),
        ctx,
        dispatcher.clone(),
    )
    .expect("mount toast driver");
    driver.set_visible(true);
    let _ = driver
        .step_frame(0.0, &dispatcher)
        .expect("step initial frame");
    (driver, rx)
}

fn sync_frame(hub: &ServiceHub, driver: &mut ComponentPanelDriver, size: (f32, f32)) {
    let ctx = SurfaceContext::new(
        NOTIFICATION_TOAST_SURFACE_ID,
        Arc::new(hub.snapshot()),
        None,
        size,
        1.0,
        true,
    );
    driver.on_context(&ctx);
    let _ = driver
        .step_frame(0.016, &ShellDispatcher::noop())
        .expect("step synced frame");
}

fn element_rect(driver: &ComponentPanelDriver, key: &str) -> [f32; 4] {
    driver
        .cpu_runtime()
        .runtime()
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element `{key}`"))
        .rect
}

fn click_point(driver: &mut ComponentPanelDriver, x: f32, y: f32) {
    driver.on_pointer_move(x, y);
    driver.on_pointer_button(x, y, PointerButton::Primary, true);
    driver.on_pointer_button(x, y, PointerButton::Primary, false);
    let _ = driver
        .step_frame(0.016, &ShellDispatcher::noop())
        .expect("step click frame");
}

fn padded_corners(rect: [f32; 4]) -> [(f32, f32); 4] {
    let [x, y, w, h] = rect;
    [
        (x + 1.5, y + 1.5),
        (x + w - 1.5, y + 1.5),
        (x + 1.5, y + h - 1.5),
        (x + w - 1.5, y + h - 1.5),
    ]
}

fn sample_action_toast(app: &str, summary: &str) -> IncomingNotification {
    IncomingNotification {
        app_name: app.to_owned(),
        summary: summary.to_owned(),
        body: "The shader update is ready for review.".to_owned(),
        actions: vec![
            "default".to_owned(),
            "Open".to_owned(),
            "reply".to_owned(),
            "Mark Read".to_owned(),
        ],
        urgency: NotificationUrgency::Normal,
        expire_timeout: 5000,
        ..IncomingNotification::default()
    }
}

fn assert_all_padded_corners_trigger(key_prefix: &str, min_size: (f32, f32), exact_size: bool) {
    for corner_idx in 0..4 {
        let hub = ServiceHub::offline();
        let id = hub
            .notifications()
            .ingest(sample_action_toast("Signal", "Alex Rivera"))
            .id;
        let (mut driver, _rx) = mount_driver(&hub, (1440.0, 900.0));
        let key = key_prefix.replace("{id}", &id.to_string());
        let rect = element_rect(&driver, &key);
        if exact_size {
            assert!(
                (rect[2] - min_size.0).abs() < 0.5 && (rect[3] - min_size.1).abs() < 0.5,
                "{key} must be {min_size:?}, got {rect:?}"
            );
        } else {
            assert!(
                rect[2] >= min_size.0 && rect[3] >= min_size.1 - 0.5,
                "{key} must be >= {min_size:?}, got {rect:?}"
            );
        }

        let (px, py) = padded_corners(rect)[corner_idx];
        click_point(&mut driver, px, py);
        assert!(
            hub.notifications().snapshot().active_toasts.is_empty(),
            "clicking {key} padded corner {corner_idx} ({px}, {py}) in {rect:?} must trigger"
        );
    }
}

fn hover_pin_arrival(
    second_app: &str,
    bottom: bool,
) -> (ServiceHub, ComponentPanelDriver, u32, u32, [f32; 4]) {
    let hub = ServiceHub::offline();
    if bottom {
        let mut cfg = hub.notifications().snapshot().config;
        cfg.anchor = NotificationAnchor::BottomRight;
        hub.notifications().update_config(cfg);
    }
    let toast_a = hub
        .notifications()
        .ingest(sample_action_toast("Signal", "Toast A"))
        .id;
    let (mut driver, _rx) = mount_driver(&hub, (1440.0, 900.0));
    let close_a_before = element_rect(&driver, &format!("toast-close-{toast_a}"));

    let (hover_x, hover_y) = padded_corners(close_a_before)[3];
    driver.on_pointer_move(hover_x, hover_y);
    let _ = driver
        .step_frame(0.016, &ShellDispatcher::noop())
        .expect("step hover frame");

    let toast_b = hub
        .notifications()
        .ingest(sample_action_toast(second_app, "Toast B"))
        .id;
    sync_frame(&hub, &mut driver, (1440.0, 900.0));
    let close_a_after = element_rect(&driver, &format!("toast-close-{toast_a}"));
    assert_eq!(
        close_a_after, close_a_before,
        "hovered toast A Dismiss must stay stationary when toast B arrives"
    );
    (hub, driver, toast_a, toast_b, close_a_after)
}

fn click_and_expect_only(
    hub: &ServiceHub,
    driver: &mut ComponentPanelDriver,
    close_rect: [f32; 4],
    expected_remaining: u32,
) {
    let (x, y) = padded_corners(close_rect)[3];
    click_point(driver, x, y);
    let remaining: Vec<u32> = hub
        .notifications()
        .snapshot()
        .active_toasts
        .iter()
        .map(kylver_services::notifications::ActiveToast::id)
        .collect();
    assert_eq!(remaining, vec![expected_remaining]);
}

fn is_default_blue_ring(inst: &rune::render::Instance) -> bool {
    let [r, g, b, a] = inst.border;
    a > 0.5
        && inst.fill[3] == 0.0
        && (r - 0.008).abs() < 0.01
        && (g - 0.095).abs() < 0.02
        && (b - 0.32).abs() < 0.03
}

fn matches_rect(a: [f32; 4], b: [f32; 4]) -> bool {
    (0..4).all(|i| (a[i] - b[i]).abs() < 0.5)
}

#[test]
fn dismiss_is_32x32_and_all_padded_corners_dismiss_the_toast() {
    assert_all_padded_corners_trigger("toast-close-{id}", (32.0, 32.0), true);
}

#[test]
fn dismiss_button_is_vertically_centered_with_app_icon_badge() {
    let hub = ServiceHub::offline();
    let id = hub
        .notifications()
        .ingest(sample_action_toast("Signal", "Alex Rivera"))
        .id;
    let (driver, _rx) = mount_driver(&hub, (1440.0, 900.0));
    let close_rect = element_rect(&driver, &format!("toast-close-{id}"));
    let badge_rect = driver
        .cpu_runtime()
        .instances()
        .iter()
        .find(|inst| {
            inst.fill[3] > 0.0
                && (inst.rect[2] - 36.0).abs() < 0.5
                && (inst.rect[3] - 36.0).abs() < 0.5
        })
        .expect("app icon badge instance")
        .rect;
    let badge_center_y = badge_rect[1] + badge_rect[3] * 0.5;
    let close_center_y = close_rect[1] + close_rect[3] * 0.5;
    assert!(
        (badge_center_y - close_center_y).abs() < 0.5,
        "badge_rect={badge_rect:?} (center_y={badge_center_y}) vs close_rect={close_rect:?} (center_y={close_center_y})"
    );
}

#[test]
fn mark_read_is_at_least_32px_tall_and_all_padded_corners_invoke_action() {
    assert_all_padded_corners_trigger("toast-act-{id}-reply", (44.0, 32.0), false);
}

#[test]
fn hovering_dismiss_pins_toast_when_new_toast_arrives_from_different_app() {
    let (hub, mut driver, _toast_a, toast_b, close_a) = hover_pin_arrival("Cargo", false);
    let close_b = element_rect(&driver, &format!("toast-close-{toast_b}"));
    assert!(close_b[1] > close_a[1] + close_a[3]);
    click_and_expect_only(&hub, &mut driver, close_a, toast_b);
}

#[test]
fn hovering_dismiss_pins_leader_when_new_toast_arrives_from_same_app() {
    let (hub, mut driver, toast_a, toast_b, close_a) = hover_pin_arrival("Signal", false);
    assert!(
        driver
            .cpu_runtime()
            .runtime()
            .elements()
            .iter()
            .any(|el| !el.exiting && el.key.as_deref() == Some(&format!("toast-caption-{toast_a}")))
    );
    click_and_expect_only(&hub, &mut driver, close_a, toast_b);
}

#[test]
fn hovering_bottom_anchored_toast_pins_position_when_new_toast_arrives() {
    let (_hub, driver, _toast_a, toast_b, close_a) = hover_pin_arrival("Cargo", true);
    let close_b = element_rect(&driver, &format!("toast-close-{toast_b}"));
    assert!(close_b[1] + close_b[3] < close_a[1]);
}

#[test]
fn toast_square_mode_uses_zero_radii_and_keyboard_navigation_works() {
    let hub = ServiceHub::offline();
    hub.apply_theme_toml("roundness = 0.0\n")
        .expect("apply square theme");
    let id = hub
        .notifications()
        .ingest(sample_action_toast("Signal", "Alex Rivera"))
        .id;
    let (mut driver, _rx) = mount_driver(&hub, (1440.0, 900.0));

    let card_rect = element_rect(&driver, &format!("toast-card-{id}"));
    let card_inst = driver
        .cpu_runtime()
        .instances()
        .iter()
        .find(|inst| inst.fill[3] > 0.0 && matches_rect(inst.rect, card_rect))
        .expect("toast card instance");
    assert_eq!(card_inst.radii, [0.0; 4]);

    let tab = KeyEvent::from(Key::Tab);
    let _ = driver.on_key(tab.clone(), true, false, &ShellDispatcher::noop());
    let _ = driver.on_key(tab, false, false, &ShellDispatcher::noop());
    let _ = driver
        .step_frame(0.016, &ShellDispatcher::noop())
        .expect("step tab frame");

    assert_eq!(
        driver.cpu_runtime().runtime().presented_focus_key(),
        Some(format!("toast-close-{id}").as_str())
    );
    assert!(
        !driver
            .cpu_runtime()
            .instances()
            .iter()
            .any(is_default_blue_ring),
        "toast focus ring must use Kylver theme color, not Rune default #15579a"
    );

    let esc = KeyEvent::from(Key::Escape);
    assert!(driver.on_key(esc.clone(), true, false, &ShellDispatcher::noop()));
    let _ = driver.on_key(esc, false, false, &ShellDispatcher::noop());
    let _ = driver
        .step_frame(0.016, &ShellDispatcher::noop())
        .expect("step escape frame");
    assert!(hub.notifications().snapshot().active_toasts.is_empty());
}
