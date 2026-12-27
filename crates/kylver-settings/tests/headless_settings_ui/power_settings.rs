// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_settings::{
    InMemorySettingsHost, KylverSettingsHost, SettingsPage, SettingsState, dispatch_pointer_button,
    view,
};
use kylver_shell_core::CpuPanelRuntime;
use kylver_tokens::ThemeOverride;
use rune::rune_a11y::{Role, Toggled};
use rune::{Key, KeyEvent, Mods, PointerButton};

use super::{Panel, click_control, open_page_at_size, step_expect_frame};

const EPS: f32 = 1.0;

const STAGE_KEYS: [&str; 4] = [
    "power-idle-dim-secs",
    "power-idle-dpms-secs",
    "power-idle-lock-secs",
    "power-idle-suspend-secs",
];

fn live_rect(rt: &Panel, key: &str) -> [f32; 4] {
    rt.runtime()
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))
        .map(|el| el.rect)
        .unwrap_or_else(|| panic!("missing live element `{key}`"))
}

fn live_text(rt: &Panel, key: &str) -> String {
    rt.runtime()
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some(key))
        .and_then(|el| el.text)
        .unwrap_or_else(|| panic!("missing live text element `{key}`"))
}

fn has_live_key(rt: &Panel, key: &str) -> bool {
    rt.runtime()
        .elements()
        .into_iter()
        .any(|el| !el.exiting && el.key.as_deref() == Some(key))
}

fn find_a11y_node(rt: &Panel, role: Role, label: &str) -> rune::rune_a11y::Node {
    rt.runtime()
        .accessibility_tree()
        .nodes
        .into_iter()
        .map(|(_, node)| node)
        .find(|n| n.role() == role && n.label() == Some(label))
        .unwrap_or_else(|| panic!("missing a11y node role={role:?} label={label:?}"))
}

fn open_default_power_at(size: (f32, f32)) -> (Arc<InMemorySettingsHost>, Panel) {
    let (host, mut rt) = open_page_at_size(SettingsPage::PowerLock, size);
    let _ = rt.update_state(|s, _| {
        s.set_screensaver_timeout_secs(150);
        s.set_dpms_timeout_secs(300);
        s.set_lock_timeout_secs(300);
        s.set_suspend_timeout_secs(0);
        true
    });
    let _ = step_expect_frame(&mut rt, "power default fixture");
    (host, rt)
}

#[test]
fn power_rename_and_keybinds_link_label() {
    let (_host, mut rt) = open_default_power_at((1440.0, 900.0));
    assert_eq!(SettingsPage::PowerLock.title(), "Power");
    let nav = find_a11y_node(&rt, Role::Button, "Power");
    assert_eq!(nav.label(), Some("Power"));

    let _ = rt.update_state(|s, _| {
        s.navigate_to(SettingsPage::Keybinds);
        true
    });
    let _ = step_expect_frame(&mut rt, "keybinds link label");
    let link = rt
        .runtime()
        .elements()
        .into_iter()
        .find(|el| !el.exiting && el.key.as_deref() == Some("keybinds-open-power-lock"))
        .expect("keybinds-open-power-lock button");
    assert_eq!(link.label.as_deref(), Some("Power"));
}

#[test]
fn idle_sequence_order_shared_mark_and_alignment_at_1440() {
    let (_host, rt) = open_default_power_at((1440.0, 900.0));
    assert_eq!(
        live_text(&rt, "power-idle-subtitle"),
        "Each delay starts at the last keyboard or pointer input."
    );
    assert_idle_stage_alignment(&rt);
    assert_shared_mark_and_saved_suspend_a11y(&rt);

    assert!(has_live_key(&rt, "power-lock-groups-row"));
    let appearance = live_rect(&rt, "power-lock-card");
    let keys = live_rect(&rt, "power-lock-keys-card");
    assert!((appearance[1] - keys[1]).abs() <= EPS);
    assert!((appearance[3] - keys[3]).abs() <= EPS);
    assert!(keys[0] > appearance[0] + appearance[2]);
}

fn assert_idle_stage_alignment(rt: &Panel) {
    let mut row_ys = Vec::new();
    let mut picker_xs = Vec::new();
    let mut picker_ws = Vec::new();
    let mut switch_rights = Vec::new();
    for key in STAGE_KEYS {
        let row_rect = live_rect(rt, &format!("settings-row-{key}"));
        let picker_rect = live_rect(rt, &format!("settings-delay-picker-{key}"));
        let switch_rect = live_rect(rt, &format!("settings-switch-{key}"));
        row_ys.push(row_rect[1]);
        picker_xs.push(picker_rect[0]);
        picker_ws.push(picker_rect[2]);
        switch_rights.push(switch_rect[0] + switch_rect[2]);
    }
    assert!(
        row_ys.windows(2).all(|w| w[1] > w[0] + EPS),
        "idle rows must render top-to-bottom in execution order: {row_ys:?}"
    );
    assert!(
        picker_xs.windows(2).all(|w| (w[1] - w[0]).abs() <= EPS)
            && picker_ws.windows(2).all(|w| (w[1] - w[0]).abs() <= EPS),
        "delay pickers must share a left column and width: xs={picker_xs:?} ws={picker_ws:?}"
    );
    let stay_awake = live_rect(rt, "settings-switch-power-stay-awake");
    let stay_awake_right = stay_awake[0] + stay_awake[2];
    assert!(
        switch_rights
            .iter()
            .all(|&r| (r - stay_awake_right).abs() <= EPS),
        "stage switches must align on the same right edge as Stay awake: {switch_rights:?} vs {stay_awake_right}"
    );
}

fn assert_shared_mark_and_saved_suspend_a11y(rt: &Panel) {
    assert_eq!(live_text(rt, "power-idle-dim-secs-delay-value"), "2.5 min");
    assert_eq!(live_text(rt, "power-idle-dpms-secs-delay-value"), "5 min");
    assert_eq!(live_text(rt, "power-idle-lock-secs-delay-value"), "5 min");
    assert_eq!(
        live_text(rt, "power-idle-suspend-secs-delay-value"),
        "15 min"
    );
    assert_eq!(
        live_text(rt, "power-idle-suspend-secs-disabled-note"),
        "Disabled \u{00B7} delay saved"
    );

    let dpms_picker = find_a11y_node(rt, Role::Button, "Turn off display (DPMS) delay");
    let lock_picker = find_a11y_node(rt, Role::Button, "Lock screen delay");
    let suspend_picker = find_a11y_node(rt, Role::Button, "Auto-suspend delay");
    let suspend_switch = find_a11y_node(rt, Role::Switch, "Auto-suspend");
    assert!(
        dpms_picker
            .description()
            .unwrap_or("")
            .contains("same time as Lock screen")
    );
    assert!(
        lock_picker
            .description()
            .unwrap_or("")
            .contains("same time as Turn off display (DPMS)")
    );
    assert!(suspend_picker.is_disabled());
    assert!(
        suspend_picker
            .description()
            .unwrap_or("")
            .contains("Saved delay: 15 min after the last keyboard or pointer input")
    );
    assert_eq!(suspend_switch.toggled(), Some(Toggled::False));
}

#[test]
fn idle_reordering_toggle_restore_and_delay_picker_interactions() {
    let (host, mut rt) = open_default_power_at((1440.0, 900.0));

    let _ = rt.update_state(|s, _| {
        s.set_lock_timeout_secs(60);
        true
    });
    let _ = step_expect_frame(&mut rt, "lock lowered to 1 min");
    rt.runtime_mut().settle_all();
    rt.mark_dirty();
    let _ = step_expect_frame(&mut rt, "lock lowered settled");
    let lock_y = live_rect(&rt, "settings-row-power-idle-lock-secs")[1];
    let dim_y = live_rect(&rt, "settings-row-power-idle-dim-secs")[1];
    let dpms_y = live_rect(&rt, "settings-row-power-idle-dpms-secs")[1];
    let suspend_y = live_rect(&rt, "settings-row-power-idle-suspend-secs")[1];
    let idle_cfg = rt.inspect_state(|s| s.shell_config.idle.clone());
    assert!(
        lock_y + EPS < dim_y,
        "Lock screen (1 min) must move ahead of Dim screen (2.5 min): cfg={idle_cfg:?} lock={lock_y} dim={dim_y} dpms={dpms_y} suspend={suspend_y}"
    );

    click_control(
        &mut rt,
        "settings-switch-power-idle-suspend-secs",
        "enable Auto-suspend",
    );
    assert_eq!(host.shell_config().idle.suspend_secs, 900);
    assert!(!has_live_key(&rt, "power-idle-suspend-secs-disabled-note"));

    click_control(
        &mut rt,
        "settings-switch-power-idle-suspend-secs",
        "disable Auto-suspend",
    );
    assert_eq!(host.shell_config().idle.suspend_secs, 0);
    assert_eq!(
        live_text(&rt, "power-idle-suspend-secs-delay-value"),
        "15 min"
    );
    assert_eq!(
        live_text(&rt, "power-idle-suspend-secs-disabled-note"),
        "Disabled \u{00B7} delay saved"
    );

    assert_delay_picker_menu_and_step(&mut rt, &host);
}

fn assert_delay_picker_menu_and_step(rt: &mut Panel, host: &InMemorySettingsHost) {
    let (px, py) = rt
        .runtime()
        .find("settings-delay-picker-power-idle-dim-secs")
        .expect("dim delay picker");
    dispatch_pointer_button(rt, px, py, PointerButton::Primary, true);
    dispatch_pointer_button(rt, px, py, PointerButton::Primary, false);
    let _ = step_expect_frame(rt, "open dim delay menu");
    assert!(has_live_key(
        rt,
        "settings-choice-power-idle-dim-secs-delay-menu"
    ));

    let _ = rt.update_state(|s, _| {
        s.open_choice = None;
        true
    });
    let _ = step_expect_frame(rt, "close dim delay menu");
    let _ = rt.update_state(|_, tx| {
        tx.focus("settings-delay-picker-power-idle-dim-secs", true);
        true
    });
    let _ = step_expect_frame(rt, "focus dim delay picker");
    let up = KeyEvent {
        key: Key::Up,
        mods: Mods::default(),
    };
    rt.runtime_mut().key(up);
    let _ = step_expect_frame(rt, "step dim delay up");
    assert_eq!(host.shell_config().idle.screensaver_secs, 180);
    assert_eq!(live_text(rt, "power-idle-dim-secs-delay-value"), "3 min");
}

fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    let ax1 = a[0] + a[2];
    let ay1 = a[1] + a[3];
    let bx1 = b[0] + b[2];
    let by1 = b[1] + b[3];
    a[0] < bx1 - 0.5 && ax1 > b[0] + 0.5 && a[1] < by1 - 0.5 && ay1 > b[1] + 0.5
}

fn assert_no_pair_overlaps(parts: &[(&str, [f32; 4])], context: &str) {
    for i in 0..parts.len() {
        for j in (i + 1)..parts.len() {
            assert!(
                !rects_overlap(parts[i].1, parts[j].1),
                "{context}: {} {:?} overlaps {} {:?}",
                parts[i].0,
                parts[i].1,
                parts[j].0,
                parts[j].1
            );
        }
    }
}

fn assert_stage_parts_readable_and_disjoint(rt: &Panel, size: (f32, f32)) {
    let (w, h) = size;
    for key in STAGE_KEYS {
        let title = live_rect(rt, &format!("settings-row-title-{key}"));
        assert!(
            title[2] >= 60.0 && title[3] > 0.0,
            "{w}x{h}: stage `{key}` title collapsed: {title:?}"
        );

        let mut parts = vec![
            ("title", title),
            ("icon", live_rect(rt, &format!("settings-stage-icon-{key}"))),
            (
                "picker",
                live_rect(rt, &format!("settings-delay-picker-{key}")),
            ),
            ("switch", live_rect(rt, &format!("settings-switch-{key}"))),
        ];
        let note_key = format!("{key}-disabled-note");
        if has_live_key(rt, &note_key) {
            parts.push(("disabled-note", live_rect(rt, &note_key)));
        }
        assert_no_pair_overlaps(&parts, &format!("{w}x{h}: stage `{key}`"));
    }
}

#[test]
fn power_compact_widths_stack_lock_groups_without_clipping() {
    for (w, h) in [(760.0, 520.0), (620.0, 560.0)] {
        let (_host, rt) = open_default_power_at((w, h));
        assert!(
            !has_live_key(&rt, "power-lock-groups-row"),
            "{w}x{h} must stack lock groups below the 880 px breakpoint"
        );
        let appearance = live_rect(&rt, "power-lock-card");
        let keys = live_rect(&rt, "power-lock-keys-card");
        assert!(
            keys[1] > appearance[1] + appearance[3],
            "{w}x{h}: keys card must sit below appearance card: {appearance:?} vs {keys:?}"
        );
        let vp = live_rect(&rt, "settings-page-scroll");
        for key in STAGE_KEYS {
            let row_rect = live_rect(&rt, &format!("settings-row-{key}"));
            assert!(
                row_rect[0] >= vp[0] - EPS && row_rect[0] + row_rect[2] <= vp[0] + vp[2] + EPS,
                "{w}x{h}: stage `{key}` rect {row_rect:?} overflows page viewport {vp:?}"
            );
        }
        assert_stage_parts_readable_and_disjoint(&rt, (w, h));

        let stay_awake = live_rect(&rt, "settings-switch-power-stay-awake");
        let right_edge = stay_awake[0] + stay_awake[2];
        for key in STAGE_KEYS {
            let sw = live_rect(&rt, &format!("settings-switch-{key}"));
            assert!(
                (sw[0] + sw[2] - right_edge).abs() <= EPS,
                "{w}x{h}: stage `{key}` switch right edge {:?} != {right_edge}",
                sw[0] + sw[2]
            );
        }
        let charge_sw = live_rect(&rt, "settings-switch-power-charge-limit-enabled");
        let lid_btn = live_rect(&rt, "settings-choice-power-lid-close-action-toggle");
        assert!(
            (charge_sw[0] + charge_sw[2] - right_edge).abs() <= EPS,
            "{w}x{h}: charge limit switch right edge {} != {right_edge}",
            charge_sw[0] + charge_sw[2]
        );
        assert!(
            (lid_btn[0] + lid_btn[2] - right_edge).abs() <= EPS,
            "{w}x{h}: lid close menu right edge {} != {right_edge}",
            lid_btn[0] + lid_btn[2]
        );
    }
}

#[test]
fn rounded_and_square_looks_preserve_power_layout_bounds() {
    let measure = |roundness: f32| {
        let host = Arc::new(InMemorySettingsHost::new());
        let trait_host: Arc<dyn KylverSettingsHost> = host;
        let mut state = SettingsState::new(trait_host, SettingsPage::PowerLock);
        state.patch_theme(ThemeOverride {
            roundness: Some(roundness),
            ..ThemeOverride::default()
        });
        let mut rt = CpuPanelRuntime::new(
            "org.kylver.Settings.test",
            state,
            view,
            (1440.0, 900.0),
            1.0,
        )
        .expect("create runtime");
        let commit = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("step frame")
            .expect("frame commit");
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);
        let keys = [
            "power-idle-card",
            "settings-delay-picker-power-idle-dim-secs",
            "settings-delay-picker-power-idle-suspend-secs",
            "power-lock-card",
            "power-lock-keys-card",
        ];
        keys.into_iter()
            .map(|k| live_rect(&rt, k))
            .collect::<Vec<_>>()
    };

    let rounded = measure(1.0);
    let square = measure(0.0);
    for (r, s) in rounded.iter().zip(square.iter()) {
        for i in 0..4 {
            assert!(
                (r[i] - s[i]).abs() <= EPS,
                "layout shifted between rounded {r:?} and square {s:?}"
            );
        }
    }
}
