// SPDX-License-Identifier: MIT

use super::*;

const CARD: &str = "luau-modal-card:kylver.polkit";
const PREFIX: &str = "luau:kylver.polkit:polkit-";

fn prompt_with_state(
    size: (f32, f32),
    scale: f32,
    args: serde_json::Value,
    (caps_lock, xkb_layout): (bool, &str),
) -> ModalLayoutHarness {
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
    {
        let mut comp = snapshot.compositor.raw().clone();
        comp.keyboard_locks.caps_lock = caps_lock;
        comp.input.keyboard.active_short_code = xkb_layout.to_owned();
        snapshot.compositor = kylver_services::KylverCompositorSnapshot::from(comp);
    }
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

fn prompt(size: (f32, f32), scale: f32, args: serde_json::Value) -> ModalLayoutHarness {
    prompt_with_state(size, scale, args, (false, "US"))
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
    assert!(inset > 0.0 && (inset - (left + width - field - w)).abs() <= 1.5);
    let [x, _, bw, _] = rect(h, "submit-btn");
    assert!((x + bw - field - w).abs() <= 1.5);
    let [cx, _, cw, _] = rect(h, "cancel-btn");
    assert!(cx >= field && cx + cw < x);
    for el in elements
        .iter()
        .filter(|el| el.text.is_some() || el.key.as_deref().is_some_and(|k| k.starts_with(PREFIX)))
    {
        let [x, y, w, bh] = el.rect;
        assert!(
            x >= left - 0.5
                && x + w <= left + width + 0.5
                && y >= top - 0.5
                && y + bh <= top + height + 0.5,
            "{:?} outside card [{left}, {top}, {width}, {height}]: {:?}",
            el.key,
            el.rect
        );
        assert!(!el.text_cut, "{:?} clipped", el.text);
    }
}

fn assert_layout(h: &ModalLayoutHarness, submit: &str) {
    let elements = h.runtime.runtime().elements();
    assert_inside_card(h, &elements);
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

fn relative_y(h: &ModalLayoutHarness, key: &str) -> f32 {
    rect(h, key)[1] - h.element_rect(CARD)[1]
}

#[test]
fn empty_authenticate_fits_at_both_card_widths() {
    for size in [(1440.0, 900.0), (400.0, 800.0)] {
        for scale in [1.0, 2.0] {
            let mut h = prompt(size, scale, json!({}));
            assert_layout(&h, "Authenticate");
            click(&mut h, "submit-btn");
            assert_eq!(texts_in(&h, "error-text"), ["Password is required"]);
        }
    }
}

#[test]
fn error_feedback_does_not_displace_account_password_or_cues() {
    let args = json!({
        "cookie": "mock",
        "message": "Authenticate to run GParted",
        "identities": ["alice", "bob"],
        "action_id": "org.freedesktop.policykit.exec"
    });
    let mut h = prompt_with_state((1440.0, 900.0), 1.0, args, (true, "US"));
    assert_layout(&h, "Authenticate");
    assert_eq!(texts_in(&h, "xkb-badge"), ["US"]);
    assert_eq!(texts_in(&h, "caps-lock-badge"), ["Caps Lock is on"]);

    let tracked = [
        "identity-selector",
        "cue-row",
        "xkb-badge",
        "caps-lock-badge",
        "password-field",
    ];
    let before: Vec<f32> = tracked.iter().map(|k| relative_y(&h, k)).collect();

    click(&mut h, "submit-btn");
    assert_layout(&h, "Authenticate");
    let err = rect(&h, "error-banner");
    let pw = rect(&h, "password-field");
    assert!(err[1] >= pw[1] + pw[3], "error must sit below field");

    let after: Vec<f32> = tracked.iter().map(|k| relative_y(&h, k)).collect();
    for (key, (y0, y1)) in tracked.iter().zip(before.iter().zip(after.iter())) {
        assert!(
            (y0 - y1).abs() <= 0.5,
            "{key} shifted vertically inside card: {y0} -> {y1}"
        );
    }
}

#[test]
fn multi_user_details_and_actions_fit_card() {
    for size in [(1440.0, 900.0), (400.0, 800.0)] {
        for scale in [1.0, 2.0] {
            let args = json!({
                "cookie": "mock", "identities": ["alice", "bob"],
                "action_id": "org.example.authenticate"
            });
            let mut h = prompt_with_state(size, scale, args, (true, "DE"));
            click(&mut h, "details-toggle");
            assert_layout(&h, "Authenticate");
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
    let mut h = prompt_with_state(size, scale, args, (true, "US"));
    let [field_x, _, field_w, _] = rect(&h, "password-field");
    for expected in identities {
        assert_layout(&h, "Authenticate");
        let selector = rect(&h, "identity-dropdown");
        assert!(
            (selector[0] - field_x).abs() <= 1.5 && (selector[2] - field_w).abs() <= 1.5,
            "selector not full width at {size:?} scale {scale}: {selector:?} vs field [{field_x}, {field_w}]"
        );
        assert_eq!(texts_in(&h, "identity-dropdown"), [expected]);
        assert_eq!(texts_in(&h, "identity-selector"), ["Account", expected]);
        click(&mut h, "identity-dropdown");
    }
    assert_eq!(texts_in(&h, "identity-dropdown"), [identities[0]]);
}

#[test]
fn four_identities_stay_inside_card_and_cycle_cleanly() {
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
            let mut h = prompt_with_state(size, scale, args, (true, "US"));
            click(&mut h, "details-toggle");
            assert_eq!(texts_in(&h, "details-panel"), ["Device:", "/dev/example"]);
            assert_eq!(texts_in(&h, "xkb-badge"), ["US"]);
            assert_eq!(texts_in(&h, "caps-lock-badge"), ["Caps Lock is on"]);
            assert_layout(&h, "Unlock");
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
    assert_layout(&h, "Authenticate");
}

#[test]
fn promptless_fingerprint_and_clamshell_banner_fit_card() {
    for size in [(1440.0, 900.0), (400.0, 800.0)] {
        for scale in [1.0, 2.0] {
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
            snapshot.power.lid_closed = true;
            let ctx = SurfaceContext::new(
                LUAU_MODAL_SURFACE_ID,
                Arc::new(snapshot),
                None,
                size,
                scale,
                true,
            );
            let args = json!({
                "cookie": "fp-layout",
                "identities": ["alice", "root"],
                "action_id": "org.freedesktop.policykit.exec",
                "message": "Authenticate with fingerprint",
                "status": { "state": "authenticating" },
                "info_message": "Place your right index finger on the reader",
                "session_active": true,
            });
            let mut h = ModalLayoutHarness::new(surface, ctx, dispatcher);
            h.open_modal(&["kylver.polkit".to_owned(), args.to_string()]);
            h.settle_and_step();

            let elements = h.runtime.runtime().elements();
            let [left, top, width, height] = h.element_rect(CARD);
            for key in ["info-banner", "clamshell-banner", "cancel-btn"] {
                let [x, y, w, bh] = rect(&h, key);
                assert!(
                    x >= left - 0.5
                        && x + w <= left + width + 0.5
                        && y >= top - 0.5
                        && y + bh <= top + height + 0.5,
                    "{key} outside card at {size:?} scale {scale}"
                );
            }
            for el in elements.iter().filter(|el| {
                el.text.is_some() && el.key.as_deref().is_some_and(|k| k.starts_with(PREFIX))
            }) {
                assert!(!el.text_cut, "{:?} clipped", el.text);
            }
            assert!(
                texts_in(&h, "clamshell-banner")
                    .iter()
                    .any(|t| t.contains("Laptop lid is closed"))
            );
        }
    }
}

#[test]
fn coding_agent_header_badge_and_reason_fit_card_at_both_widths() {
    let long_cmd = "/usr/bin/systemd-run --unit=kylver-upgrade --property=Description=SystemUpgrade /usr/bin/pacman -Syu";
    let truncated_cmd = format!(
        "{} ... {}",
        &long_cmd[..38],
        &long_cmd[long_cmd.len() - 37..]
    );
    for cmd in ["/usr/bin/pacman -Syu", truncated_cmd.as_str(), long_cmd] {
        for size in [(1440.0, 900.0), (400.0, 800.0)] {
            for scale in [1.0, 2.0] {
                let args = json!({
                    "cookie": "agent-cookie",
                    "action_id": "org.freedesktop.policykit.exec",
                    "message": "Authentication is needed to run pacman",
                    "identities": ["alice"],
                    "details": {
                        "program": "/usr/bin/pacman",
                        "command_line": cmd,
                    },
                    "requester": {
                        "id": "claude-code",
                        "name": "Claude Code",
                        "pid": 4242,
                    },
                    "expected_reason": "Install requested system packages and refresh package database",
                });
                let mut h = prompt_with_state(size, scale, args, (false, "US"));
                assert_layout(&h, "Authenticate");
                assert_eq!(
                    texts_in(&h, "title"),
                    ["Authorize Claude Code to run command"]
                );
                assert_eq!(texts_in(&h, "subtitle"), [cmd]);
                assert_eq!(texts_in(&h, "agent-badge"), ["Claude Code"]);
                assert_eq!(
                    texts_in(&h, "reason-banner"),
                    [
                        "Reported reason:",
                        "Install requested system packages and refresh package database"
                    ]
                );
                click(&mut h, "submit-btn");
                assert_eq!(texts_in(&h, "error-text"), ["Password is required"]);
            }
        }
    }
}

#[test]
fn non_agent_expected_reason_keeps_default_header_and_resets_on_reopen() {
    let args = json!({
        "cookie": "agent-reset-1",
        "action_id": "org.freedesktop.policykit.exec",
        "message": "Authenticate to run pacman",
        "details": { "command_line": "/usr/bin/pacman -Syu" },
        "expected_reason": "Update system packages",
    });
    let mut h = prompt((400.0, 800.0), 1.0, args);
    assert_layout(&h, "Authenticate");
    assert_eq!(texts_in(&h, "title"), ["Authenticate to run pacman"]);
    assert_eq!(
        texts_in(&h, "reason-banner"),
        ["Reported reason:", "Update system packages"]
    );
    assert!(
        !h.runtime
            .runtime()
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("luau:kylver.polkit:polkit-agent-badge"))
    );

    // Reopening with an agent prompt updates header; reopening empty clears agent and reason.
    let agent_args = json!({
        "cookie": "agent-reset-2",
        "action_id": "org.freedesktop.policykit.exec",
        "message": "Authenticate to run pacman",
        "details": { "command_line": "/usr/bin/pacman -Syu" },
        "requester": { "id": "antigravity", "name": "Antigravity" },
        "expected_reason": "Agent update",
    });
    h.open_modal(&["kylver.polkit".to_owned(), agent_args.to_string()]);
    h.settle_and_step();
    assert_eq!(
        texts_in(&h, "title"),
        ["Authorize Antigravity to run command"]
    );
    assert_eq!(texts_in(&h, "agent-badge"), ["Antigravity"]);

    h.open_modal(&["kylver.polkit".to_owned()]);
    h.settle_and_step();
    assert_eq!(texts_in(&h, "title"), ["Authentication is required"]);
    assert!(!h.runtime.runtime().elements().iter().any(|e| matches!(
        e.key.as_deref(),
        Some("luau:kylver.polkit:polkit-agent-badge" | "luau:kylver.polkit:polkit-reason-banner")
    )));
    assert_layout(&h, "Authenticate");
}

#[test]
fn coding_agent_prompt_fits_in_square_corner_mode() {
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
    snapshot.theme.tokens.base_radius = 0.0;
    let ctx = SurfaceContext::new(
        LUAU_MODAL_SURFACE_ID,
        Arc::new(snapshot),
        None,
        (400.0, 800.0),
        1.0,
        true,
    );
    let args = json!({
        "cookie": "agent-square",
        "action_id": "org.freedesktop.policykit.exec",
        "details": { "command_line": "/usr/bin/systemctl restart sshd" },
        "requester": { "id": "opencode", "name": "OpenCode", "pid": 99 },
        "expected_reason": "Reload SSH configuration",
    });
    let mut h = ModalLayoutHarness::new(surface, ctx, dispatcher);
    h.open_modal(&["kylver.polkit".to_owned(), args.to_string()]);
    h.settle_and_step();
    assert_layout(&h, "Authenticate");
    assert_eq!(texts_in(&h, "agent-badge"), ["OpenCode"]);
    assert_eq!(
        texts_in(&h, "reason-banner"),
        ["Reported reason:", "Reload SSH configuration"]
    );
}

#[test]
fn agent_target_user_detail_message_and_long_prompt_label_fit_narrow_card() {
    let args = json!({
        "cookie": "agent-user-wrap",
        "action_id": "org.freedesktop.policykit.exec",
        "message": "Authentication is needed to run /usr/bin/psql as user postgres",
        "identities": ["alice"],
        "details": {
            "program": "/usr/bin/psql",
            "command_line": "/usr/bin/psql -U postgres",
            "user": "postgres",
        },
        "requester": {
            "id": "claude-code",
            "name": "Claude Code",
        },
        "expected_reason": "Inspect database schema",
        "prompt_text": "Enter hardware authenticator PIN code:",
    });
    let mut h = prompt_with_state((400.0, 800.0), 1.0, args, (true, "DE"));
    assert_layout(&h, "Authenticate");
    assert_eq!(
        texts_in(&h, "title"),
        ["Authorize Claude Code to run command as postgres"]
    );
    click(&mut h, "details-toggle");
    let detail_texts = texts_in(&h, "details-panel");
    assert!(
        detail_texts.contains(&"Message:".to_owned())
            && detail_texts.contains(
                &"Authentication is needed to run /usr/bin/psql as user postgres".to_owned()
            ),
        "expected original message in details panel, got {detail_texts:?}"
    );
}
