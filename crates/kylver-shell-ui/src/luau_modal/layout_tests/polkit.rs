// SPDX-License-Identifier: MIT

use super::*;

const CARD: &str = "luau-modal-card:kylver.polkit";
const PREFIX: &str = "luau:kylver.polkit:polkit-";

fn prompt(size: (f32, f32), scale: f32, args: serde_json::Value) -> ModalLayoutHarness {
    let mut mgr = ExtensionManager::with_dirs(
        Arc::new(NoopHostBridge),
        Some(bundled_extensions_dir()),
        None,
    );
    assert!(mgr.discover_and_load().is_empty());
    let dispatcher = ShellDispatcher::noop();
    let surface = LuauModalSurface::new(
        Arc::new(Mutex::new(mgr)),
        ActiveModalState::new(),
        dispatcher.clone(),
    );
    let mut snapshot = ServiceHub::offline().snapshot();
    snapshot.theme.tokens.motion.animations_enabled = false;
    let ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::new(snapshot),
        None,
        size,
        scale,
        true,
    );
    let mut h = ModalLayoutHarness::new(surface, ctx, dispatcher);
    h.open_modal(&["kylver.polkit".to_owned(), args.to_string()]);
    h.settle_and_step();
    h
}

fn rect(h: &ModalLayoutHarness, key: &str) -> [f32; 4] {
    h.element_rect(&format!("{PREFIX}{key}"))
}

fn click(h: &mut ModalLayoutHarness, key: &str) {
    let [x, y, w, height] = rect(h, key);
    h.click(x + w * 0.5, y + height * 0.5);
    h.settle_and_step();
}

fn assert_inside_card(h: &ModalLayoutHarness, elements: &[rune::ElementInfo]) {
    let [left, top, width, height] = h.element_rect(CARD);
    let [field, _, w, _] = rect(h, "password-field");
    let inset = field - left;
    assert!(inset > 0.0 && (inset - (left + width - field - w)).abs() < 1.0);
    let [x, _, bw, _] = rect(h, "submit-btn");
    assert!((x + bw - field - w).abs() < 1.0);
    let [cx, _, cw, _] = rect(h, "cancel-btn");
    assert!(cx >= field && cx + cw < x);
    for el in elements
        .iter()
        .filter(|el| el.text.is_some() || el.key.as_deref().is_some_and(|k| k.starts_with(PREFIX)))
    {
        let [x, y, w, bh] = el.rect;
        assert!(
            x >= left && x + w <= left + width && y >= top && y + bh <= top + height,
            "{:?} outside card: {:?}",
            el.key,
            el.rect
        );
        assert!(!el.text_cut, "{:?} clipped", el.text);
    }
}

fn assert_layout(h: &ModalLayoutHarness, submit: &str, hint: &str) {
    let elements = h.runtime.runtime().elements();
    assert_inside_card(h, &elements);
    assert_eq!(texts_in(h, "footer-hint"), [hint]);
    for (key, label) in [("cancel-btn", "Cancel"), ("submit-btn", submit)] {
        let button = rect(h, key);
        let text = elements
            .iter()
            .find(|el| el.text.as_deref() == Some(label))
            .expect("button label");
        assert!(!text.text_cut && text.rect[2] < button[2]);
        for axis in 0..2 {
            let center = |r: [f32; 4]| r[axis] + r[axis + 2] * 0.5;
            assert!((center(text.rect) - center(button)).abs() < 1.0, "{label}");
        }
    }
}

#[test]
fn empty_authenticate_fits_at_both_card_widths() {
    for size in [(1440.0, 900.0), (400.0, 800.0)] {
        for scale in [1.0, 2.0] {
            let mut h = prompt(size, scale, json!({}));
            assert_layout(&h, "Authenticate", "Enter submit · Esc cancel");
            click(&mut h, "submit-btn");
            assert_eq!(texts_in(&h, "error-text"), ["Password is required"]);
        }
    }
}

#[test]
fn multi_user_shortcuts_and_actions_fit_the_password_field() {
    for size in [(1440.0, 900.0), (400.0, 800.0)] {
        for scale in [1.0, 2.0] {
            let args = json!({
                "cookie": "mock", "identities": ["alice", "bob"],
                "action_id": "org.example.authenticate"
            });
            let mut h = prompt(size, scale, args);
            click(&mut h, "details-toggle");
            assert_layout(
                &h,
                "Authenticate",
                "Enter submit · Tab switch user · Esc cancel",
            );
            click(&mut h, "submit-btn");
            assert_eq!(texts_in(&h, "error-text"), ["Password is required"]);
        }
    }
}

fn assert_identity_selector_cycle(size: (f32, f32), scale: f32) {
    let identities = [
        "administration",
        "helpdesk-team",
        "operations-user",
        "service-manager",
    ];
    let args = json!({
        "cookie": "mock",
        "identities": identities,
        "action_id": "org.example.authenticate"
    });
    let mut h = prompt(size, scale, args);
    let [field_x, _, field_w, _] = rect(&h, "password-field");
    for expected in identities {
        assert_layout(
            &h,
            "Authenticate",
            "Enter submit · Tab switch user · Esc cancel",
        );
        let selector = rect(&h, "identity-dropdown");
        let hint = rect(&h, "identity-tab-hint");
        assert!(
            (selector[0] - field_x).abs() < 1.0 && (selector[2] - field_w).abs() < 1.0,
            "selector not full width at {size:?} scale {scale}: {selector:?} vs field [{field_x}, {field_w}]"
        );
        assert!(
            hint[1] >= selector[1] + selector[3],
            "hint {hint:?} overlaps selector {selector:?} at {size:?} scale {scale}"
        );
        assert_eq!(texts_in(&h, "identity-dropdown"), [expected]);
        assert_eq!(
            texts_in(&h, "identity-selector"),
            ["Account", expected, "Tab / Shift+Tab switch account"]
        );
        click(&mut h, "identity-dropdown");
    }
    assert_eq!(texts_in(&h, "identity-dropdown"), [identities[0]]);
}

#[test]
fn four_identities_stay_inside_card_and_cycle_without_overlapping_hint() {
    for size in [(1280.0, 720.0), (400.0, 800.0)] {
        for scale in [1.0, 2.0] {
            assert_identity_selector_cycle(size, scale);
        }
    }
}

#[test]
fn unlock_fits_and_only_lists_the_device_once() {
    for size in [(1440.0, 900.0), (400.0, 800.0)] {
        for scale in [1.0, 2.0] {
            let args = json!({"mode":"drive_unlock", "label":"Backup", "device":"/dev/example"});
            let mut h = prompt(size, scale, args);
            click(&mut h, "details-toggle");
            assert_eq!(texts_in(&h, "details-panel"), ["Device:", "/dev/example"]);
            assert_layout(&h, "Unlock", "Enter submit · Esc cancel");
            click(&mut h, "submit-btn");
            assert_eq!(texts_in(&h, "error-text"), ["Passphrase is required"]);
        }
    }
}

fn texts_in(h: &ModalLayoutHarness, key: &str) -> Vec<String> {
    let [x, y, w, height] = rect(h, key);
    h.runtime
        .runtime()
        .elements()
        .into_iter()
        .filter(|el| {
            let [left, top, width, bh] = el.rect;
            (x..x + w).contains(&(left + width * 0.5))
                && (y..y + height).contains(&(top + bh * 0.5))
        })
        .filter_map(|e| e.text)
        .collect()
}

#[test]
fn queued_drive_shows_the_supplied_action_id() {
    let args = json!({
        "cookie": "mock", "action_id": "org.kylver.drive-unlock",
        "details": {"device": "/dev/example"},
        "kind": {"kind":"drive-unlock", "label":"Backup", "device":"/dev/example"}
    });
    let mut h = prompt((400.0, 800.0), 1.0, args);
    click(&mut h, "details-toggle");
    assert_eq!(
        texts_in(&h, "details-panel"),
        [
            "Action:",
            "org.kylver.drive-unlock",
            "Device:",
            "/dev/example"
        ]
    );
}

#[test]
fn reopening_empty_prompt_clears_drive_details_and_passphrase_hint() {
    let args = json!({"mode":"drive_unlock", "device":"/dev/example", "action_id":"/dev/example"});
    let mut h = prompt((400.0, 800.0), 2.0, args);
    click(&mut h, "details-toggle");
    assert_eq!(texts_in(&h, "details-panel"), ["Device:", "/dev/example"]);
    h.open_modal(&["kylver.polkit".to_owned()]);
    h.settle_and_step();
    assert_eq!(texts_in(&h, "password-display"), ["Enter password..."]);
    assert!(
        !h.runtime
            .runtime()
            .elements()
            .iter()
            .any(|e| { e.key.as_deref() == Some("luau:kylver.polkit:polkit-details-toggle") })
    );
    assert_layout(&h, "Authenticate", "Enter submit · Esc cancel");
}
