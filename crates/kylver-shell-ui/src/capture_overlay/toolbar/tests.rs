// SPDX-License-Identifier: MIT

use super::*;
use crate::capture_overlay::CaptureOverlay;
use kylver_protocol::ipc::CaptureTarget;
use kylver_shell_core::{PanelDriver, ShellDispatcher};
use rune::{ElementInfo, PointerButton};

fn render_at(
    mode: CaptureOverlayMode,
    target: CaptureTargetKind,
    viewport: (f32, f32),
    overview: bool,
) -> Vec<ElementInfo> {
    let (mut overlay, _rx) = open_overlay_at(mode, target, viewport, overview);
    let disp = overlay.dispatcher.clone();
    overlay
        .inner
        .cpu_runtime_mut()
        .inspect_state(|st| st.drain_actions(&disp));
    overlay.inner.cpu_runtime().runtime().elements()
}

fn open_overlay_at(
    mode: CaptureOverlayMode,
    target: CaptureTargetKind,
    viewport: (f32, f32),
    overview: bool,
) -> (CaptureOverlay, std::sync::mpsc::Receiver<ShellAction>) {
    let (tx, rx) = std::sync::mpsc::channel();
    let disp = ShellDispatcher::from_mpsc(tx);
    let mut overlay = CaptureOverlay::new(disp).expect("create CaptureOverlay");
    overlay.set_visible(true);
    overlay.set_viewport(viewport, 1.0);
    let _ = overlay.inner.cpu_runtime_mut().update_state(|st, _tx| {
        st.overview_active = overview;
        st.open_with_mode(mode);
        st.set_target_kind(target);
        true
    });
    step_overlay(&mut overlay);
    let disp2 = overlay.dispatcher.clone();
    overlay
        .inner
        .cpu_runtime_mut()
        .inspect_state(|st| st.drain_actions(&disp2));
    let _ = rx.try_iter().count();
    (overlay, rx)
}

fn step_overlay(overlay: &mut CaptureOverlay) {
    let disp = overlay.dispatcher.clone();
    if let Some(meta) = overlay.step_frame(0.016, &disp).expect("step overlay") {
        overlay.on_frame_done(meta.slot_idx, meta.frame_seq);
    }
}

fn find_rect(elems: &[ElementInfo], key: &str) -> [f32; 4] {
    elems
        .iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element `{key}`"))
        .rect
}

fn expected_keys(mode: CaptureOverlayMode, overview: bool) -> Vec<&'static str> {
    let mut keys = vec!["cap-mode-shot", "cap-mode-video", "cap-target-region"];
    if !overview {
        keys.push("cap-target-window");
    }
    keys.extend(["cap-target-screen", "cap-toggle-cursor"]);
    match mode {
        CaptureOverlayMode::Screenshot => keys.push("cap-toggle-clipboard"),
        CaptureOverlayMode::Video => {
            keys.extend(["cap-toggle-sys-audio", "cap-toggle-mic", "cap-toggle-fps"]);
        }
    }
    keys.extend(["cap-cancel", "cap-cta-go"]);
    keys
}

fn assert_contained(outer: [f32; 4], inner: [f32; 4], label: &str) {
    let [bx, by, bw, bh] = outer;
    let [x, y, w, h] = inner;
    assert!(
        w > 0.0 && h > 0.0,
        "{label} has non-positive size {inner:?}"
    );
    assert!(
        x >= bx - 0.1 && y >= by - 0.1 && x + w <= bx + bw + 0.1 && y + h <= by + bh + 0.1,
        "{label} rect {inner:?} escapes bounds {outer:?}"
    );
}

fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    let eps = 0.5;
    a[0] + a[2] > b[0] + eps
        && b[0] + b[2] > a[0] + eps
        && a[1] + a[3] > b[1] + eps
        && b[1] + b[3] > a[1] + eps
}

#[test]
fn panel_contains_every_control_across_viewports_modes_and_targets() {
    let viewports = [(1280.0, 720.0), (800.0, 600.0), (640.0, 480.0)];
    let modes = [CaptureOverlayMode::Screenshot, CaptureOverlayMode::Video];
    let targets = [
        CaptureTargetKind::Region,
        CaptureTargetKind::Window,
        CaptureTargetKind::FullScreen,
    ];

    for viewport in viewports {
        for mode in modes {
            for target in targets {
                assert_panel_layout(mode, target, viewport, false);
                assert_panel_layout(mode, target, viewport, true);
            }
        }
    }
}

fn assert_panel_layout(
    mode: CaptureOverlayMode,
    target: CaptureTargetKind,
    (vw, vh): (f32, f32),
    overview: bool,
) {
    let ctx = format!("{mode:?}/{target:?}/overview={overview}@{vw}x{vh}");
    let vp = [0.0, 0.0, vw, vh];
    let elems = render_at(mode, target, (vw, vh), overview);
    let pill = find_rect(&elems, "capture-toolbar-pill");
    assert_contained(vp, pill, &format!("pill ({ctx})"));

    let centered = target != CaptureTargetKind::FullScreen;
    if centered {
        let cy = pill[1] + pill[3] * 0.5;
        assert!(
            (cy - vh * 0.5).abs() < 2.0,
            "guidance panel not vertically centered ({ctx}): {pill:?}"
        );
    } else {
        assert!(
            (pill[1] + pill[3] - (vh - TOOLBAR_BOTTOM_MARGIN)).abs() < 1.0,
            "docked panel bottom misaligned ({ctx}): {pill:?}"
        );
    }

    let rects: Vec<(&str, [f32; 4])> = expected_keys(mode, overview)
        .into_iter()
        .map(|k| (k, find_rect(&elems, k)))
        .collect();
    for &(key, rect) in &rects {
        assert_contained(pill, rect, &format!("{key} in pill ({ctx})"));
        assert_contained(vp, rect, &format!("{key} in viewport ({ctx})"));
    }
    assert_no_overlaps(&rects, &ctx);

    let cancel = find_rect(&elems, "cap-cancel");
    let cta = find_rect(&elems, "cap-cta-go");
    assert!(
        cancel[0] + cancel[2] <= cta[0] + 0.1,
        "cancel must precede primary action ({ctx})"
    );
}

fn assert_no_overlaps(rects: &[(&str, [f32; 4])], ctx: &str) {
    for (i, &(ka, ra)) in rects.iter().enumerate() {
        for &(kb, rb) in &rects[i + 1..] {
            assert!(
                !rects_overlap(ra, rb),
                "{ka} {ra:?} overlaps {kb} {rb:?} ({ctx})"
            );
        }
    }
}

#[test]
fn narrow_panel_primary_and_cancel_buttons_are_clickable() {
    for (vw, vh) in [(800.0, 600.0), (640.0, 480.0)] {
        for mode in [CaptureOverlayMode::Screenshot, CaptureOverlayMode::Video] {
            assert_primary_and_cancel_clicks(mode, (vw, vh));
        }
    }
}

fn assert_primary_and_cancel_clicks(mode: CaptureOverlayMode, viewport: (f32, f32)) {
    let (mut overlay, rx) = open_overlay_at(mode, CaptureTargetKind::FullScreen, viewport, false);
    let elems = overlay.inner.cpu_runtime().runtime().elements();
    let cta = find_rect(&elems, "cap-cta-go");
    click_rect(&mut overlay, cta);
    let actions: Vec<ShellAction> = rx.try_iter().collect();
    assert_eq!(actions.len(), 2, "{mode:?}@{viewport:?}: {actions:?}");
    assert_eq!(actions[0], ShellAction::CloseCaptureOverlay);
    assert_capture_action(&actions[1], mode);

    let (mut overlay, rx) = open_overlay_at(mode, CaptureTargetKind::FullScreen, viewport, false);
    let elems = overlay.inner.cpu_runtime().runtime().elements();
    let cancel = find_rect(&elems, "cap-cancel");
    click_rect(&mut overlay, cancel);
    let actions: Vec<ShellAction> = rx.try_iter().collect();
    assert_eq!(actions, vec![ShellAction::CloseCaptureOverlay]);
}

#[test]
fn fallback_toolbar_hit_box_covers_centered_and_docked_panels() {
    let mut st = CaptureOverlayState {
        viewport: (1280.0, 720.0),
        target_kind: CaptureTargetKind::Region,
        ..CaptureOverlayState::default()
    };
    assert!(st.is_over_toolbar(640.0, 360.0));
    assert!(!st.is_over_toolbar(40.0, 40.0));

    st.target_kind = CaptureTargetKind::FullScreen;
    assert!(st.is_over_toolbar(640.0, 720.0 - TOOLBAR_BOTTOM_MARGIN - 80.0));
    assert!(!st.is_over_toolbar(640.0, 100.0));
}

fn assert_capture_action(shell_action: &ShellAction, mode: CaptureOverlayMode) {
    use kylver_protocol::ipc::CaptureAction;
    let ShellAction::CaptureRequest { action, args_json } = shell_action else {
        panic!("expected CaptureRequest, got {shell_action:?}");
    };
    let parsed: CaptureAction = serde_json::from_str(args_json).expect("decode CaptureAction");
    match (mode, action.as_str(), parsed) {
        (
            CaptureOverlayMode::Screenshot,
            "screenshot",
            CaptureAction::Screenshot {
                target: CaptureTarget::FullScreen,
                ..
            },
        )
        | (
            CaptureOverlayMode::Video,
            "record-start",
            CaptureAction::RecordStart {
                target: CaptureTarget::FullScreen,
                ..
            },
        ) => {}
        other => panic!("unexpected capture action for {mode:?}: {other:?}"),
    }
}

#[test]
fn scaled_text_and_square_mode_preserve_containment_and_zero_overlap() {
    let mut sizes_by_base = Vec::new();
    for (base_size, roundness, family) in [
        (12.0, 1.0, "Inter"),
        (15.0, 0.0, "FiraCode Nerd Font Propo"),
    ] {
        for vp in [(1280.0, 720.0), (800.0, 600.0), (640.0, 480.0)] {
            let (mut overlay, _rx) = open_overlay_at(
                CaptureOverlayMode::Video,
                CaptureTargetKind::Region,
                vp,
                false,
            );
            let mut tokens = kylver_tokens::preset_by_name("kylver").expect("kylver");
            tokens.roundness = roundness;
            tokens.typography.base_size = base_size;
            tokens.typography.sans = family.to_owned();
            tokens.typography.mono = family.to_owned();
            let _ = overlay.inner.cpu_runtime_mut().update_state(|st, tx| {
                st.look = kylver_kit::look::KylverLook::from_tokens(&tokens);
                let (s_fam, m_fam) = crate::shell_font_families_for_look(&st.look, None);
                tx.set_font_families(s_fam, m_fam);
                true
            });
            step_overlay(&mut overlay);
            step_overlay(&mut overlay);
            let elems = overlay.inner.cpu_runtime().runtime().elements();
            let pill = find_rect(&elems, "capture-toolbar-pill");
            let vp_rect = [0.0, 0.0, vp.0, vp.1];
            assert_contained(vp_rect, pill, "scaled pill");
            let rects: Vec<(&str, [f32; 4])> = expected_keys(CaptureOverlayMode::Video, false)
                .into_iter()
                .map(|k| (k, find_rect(&elems, k)))
                .collect();
            for &(key, rect) in &rects {
                assert_contained(pill, rect, key);
                assert_contained(vp_rect, rect, key);
            }
            assert_no_overlaps(&rects, &format!("base={base_size}@{vp:?}"));
            if vp == (1280.0, 720.0) {
                sizes_by_base.push(find_rect(&elems, "cap-cta-go")[3]);
            }
        }
    }
    assert!(sizes_by_base[1] > sizes_by_base[0]);
}

#[test]
fn wide_video_controls_spread_evenly_across_row() {
    let elems = render_at(
        CaptureOverlayMode::Video,
        CaptureTargetKind::Region,
        (1280.0, 720.0),
        false,
    );
    let keys = [
        "cap-toggle-cursor",
        "cap-toggle-sys-audio",
        "cap-toggle-mic",
        "cap-toggle-fps",
    ];
    let rects: Vec<[f32; 4]> = keys.iter().map(|k| find_rect(&elems, k)).collect();
    let gaps: Vec<f32> = rects
        .windows(2)
        .map(|w| w[1][0] - (w[0][0] + w[0][2]))
        .collect();
    let spread = gaps.iter().copied().fold(0.0_f32, f32::max)
        - gaps.iter().copied().fold(f32::INFINITY, f32::min);
    assert!(
        spread <= 1.0,
        "wide video controls gaps are not evenly distributed: {gaps:?}"
    );
    let row = find_rect(&elems, "cap-controls-row");
    assert!((rects[0][0] - row[0]).abs() <= 1.0);
    assert!(((rects[3][0] + rects[3][2]) - (row[0] + row[2])).abs() <= 1.0);
}

#[test]
fn tab_focus_cycles_interactive_controls_and_skips_disabled_cta() {
    let (mut overlay, _rx) = open_overlay_at(
        CaptureOverlayMode::Video,
        CaptureTargetKind::Region,
        (1280.0, 720.0),
        false,
    );
    let disp = overlay.dispatcher.clone();
    overlay.on_keyboard_enter();
    let expected = [
        "cap-mode-shot",
        "cap-mode-video",
        "cap-target-region",
        "cap-target-window",
        "cap-target-screen",
        "cap-toggle-cursor",
        "cap-toggle-sys-audio",
        "cap-toggle-mic",
        "cap-toggle-fps",
        "cap-cancel",
    ];
    let mut visited = Vec::new();
    for _ in 0..expected.len() {
        overlay.on_key(rune::KeyEvent::from(rune::Key::Tab), true, false, &disp);
        step_overlay(&mut overlay);
        visited.push(
            overlay
                .inner
                .cpu_runtime()
                .runtime()
                .presented_focus_key()
                .unwrap_or("")
                .to_owned(),
        );
    }
    assert_eq!(visited, expected);

    overlay.on_key(rune::KeyEvent::from(rune::Key::Tab), true, false, &disp);
    step_overlay(&mut overlay);
    assert_eq!(
        overlay.inner.cpu_runtime().runtime().presented_focus_key(),
        Some("cap-mode-shot"),
        "disabled CTA must be skipped in tab order"
    );

    let (mut fs_overlay, _rx) = open_overlay_at(
        CaptureOverlayMode::Video,
        CaptureTargetKind::FullScreen,
        (1280.0, 720.0),
        false,
    );
    let fs_disp = fs_overlay.dispatcher.clone();
    fs_overlay.on_keyboard_enter();
    for _ in 0..expected.len() + 1 {
        fs_overlay.on_key(rune::KeyEvent::from(rune::Key::Tab), true, false, &fs_disp);
        step_overlay(&mut fs_overlay);
    }
    assert_eq!(
        fs_overlay
            .inner
            .cpu_runtime()
            .runtime()
            .presented_focus_key(),
        Some("cap-cta-go"),
        "enabled CTA must be reachable via Tab"
    );
}

fn click_rect(overlay: &mut CaptureOverlay, rect: [f32; 4]) {
    let (x, y) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
    overlay.on_pointer_move(x, y);
    overlay.on_pointer_button(x, y, PointerButton::Primary, true);
    overlay.on_pointer_button(x, y, PointerButton::Primary, false);
    step_overlay(overlay);
}
