// SPDX-License-Identifier: MIT

use std::sync::{Arc, Mutex};

use kylver_protocol::ipc::{HdrPopoverStateSnapshot, HdrRevertPendingSnapshot};
use kylver_services::ServiceHub;
use kylver_shell_core::{
    HDR_POPOVER_SURFACE_ID, PanelDriver, ShellAction, ShellDispatcher, SurfaceContext,
};
use kylver_tokens::hdr::{
    ClearableF32, HdrPatchField, HdrRuleSource, InverseToneMapMode, OverriddenFieldMask,
    SaveScopeAvailability, SdrPatchField, builtin_hdr_presets,
};
use rune::{FontSmoothing, Key, KeyEvent, Mods, PointerButton};

use super::*;

pub(super) struct TestPopover {
    pub(super) surface: HdrPopoverSurface,
    actions: Arc<Mutex<Vec<ShellAction>>>,
}

impl TestPopover {
    pub(super) fn new() -> Self {
        let actions = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&actions);
        let disp = ShellDispatcher::new(move |act| {
            sink.lock().expect("actions lock").push(act);
        });
        let mut surface = HdrPopoverSurface::new(disp).expect("create HdrPopoverSurface");
        surface.set_viewport((1920.0, 1080.0), 1.0);
        surface.set_visible(true);
        Self { surface, actions }
    }

    pub(super) fn take_actions(&self) -> Vec<ShellAction> {
        let mut g = self.actions.lock().expect("actions lock");
        std::mem::take(&mut *g)
    }

    pub(super) fn send_snapshot(&mut self, snap: &HdrPopoverStateSnapshot) {
        let json = serde_json::to_string(snap).expect("serialize snap");
        let disp = self.surface.dispatcher.clone();
        self.surface
            .on_command("snapshot", &[json], &disp)
            .expect("apply snapshot");
        self.step();
    }

    pub(super) fn step(&mut self) {
        let disp = self.surface.dispatcher.clone();
        if let Some(meta) = self.surface.step_frame(0.016, &disp).expect("step_frame") {
            self.surface.on_frame_done(meta.slot_idx, meta.frame_seq);
        }
    }

    pub(super) fn press_key(&mut self, key: Key, mods: Mods) {
        let disp = self.surface.dispatcher.clone();
        let ev = KeyEvent { key, mods };
        let _ = self.surface.on_key(ev.clone(), true, false, &disp);
        let _ = self.surface.on_key(ev, false, false, &disp);
        self.step();
    }

    pub(super) fn element_texts(&self) -> Vec<String> {
        self.surface
            .inner
            .cpu_runtime()
            .runtime()
            .elements()
            .into_iter()
            .filter_map(|e| e.text)
            .collect()
    }

    pub(super) fn element_rect(&self, key: &str) -> [f32; 4] {
        self.surface
            .inner
            .cpu_runtime()
            .runtime()
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("element `{key}` not found"))
            .rect
    }

    pub(super) fn state(&self) -> &HdrPopoverState {
        &self.surface.inner.cpu_runtime().runtime().state
    }

    fn drag_slider_endpoint(&mut self, key: &str, right: bool) {
        let rect = self.element_rect(key);
        let y = rect[1] + rect[3] * 0.5;
        let x = if right {
            rect[0] + rect[2] - 0.5
        } else {
            rect[0] + 0.5
        };
        self.surface.on_pointer_move(x, y);
        self.surface
            .on_pointer_button(x, y, PointerButton::Primary, true);
        self.surface.on_pointer_move(x, y);
        self.surface
            .on_pointer_button(x, y, PointerButton::Primary, false);
        self.step();
    }

    pub(super) fn click_key(&mut self, key: &str) {
        let rect = self.element_rect(key);
        let x = rect[0] + rect[2] * 0.5;
        let y = rect[1] + rect[3] * 0.5;
        self.surface.on_pointer_move(x, y);
        self.surface
            .on_pointer_button(x, y, PointerButton::Primary, true);
        self.surface
            .on_pointer_button(x, y, PointerButton::Primary, false);
        self.step();
    }
}

pub(super) fn sdr_snapshot(output_hdr_enabled: bool) -> HdrPopoverStateSnapshot {
    HdrPopoverStateSnapshot {
        target_window_id: Some(101),
        target_window_title: "Firefox".to_owned(),
        target_app_id: "firefox".to_owned(),
        target_content_is_hdr: false,
        target_content_transfer: "sRGB".to_owned(),
        target_content_primaries: "Rec.709".to_owned(),
        output_name: "DP-1".to_owned(),
        output_hdr_capable: true,
        output_hdr_enabled,
        output_hdr_active: output_hdr_enabled,
        output_effective_peak_nits: 1000,
        save_scope_availability: SaveScopeAvailability {
            app_global: true,
            app_output: true,
            window_global: true,
            window_output: true,
        },
        can_delete_saved_rule: true,
        presets: builtin_hdr_presets(),
        ..HdrPopoverStateSnapshot::default()
    }
}

fn hdr_snapshot(output_hdr_enabled: bool) -> HdrPopoverStateSnapshot {
    let mut snap = sdr_snapshot(output_hdr_enabled);
    snap.target_window_id = Some(202);
    snap.target_window_title = "Cyberpunk 2077".to_owned();
    snap.target_app_id = "steam_app_1091500".to_owned();
    snap.target_content_is_hdr = true;
    snap.target_content_transfer = "PQ".to_owned();
    snap.target_content_primaries = "BT.2020".to_owned();
    snap.target_content_max_nits = Some(1000);
    snap
}

#[test]
fn sdr_and_hdr_targets_enforce_cpu_font_smoothing_and_blur_rect_tracks_layout() {
    let mut p = TestPopover::new();
    assert_eq!(
        p.surface.cpu_runtime_mut().font_smoothing(),
        FontSmoothing::Off
    );
    assert_eq!(HdrPopoverSurface::panel_id(), HDR_POPOVER_SURFACE_ID);

    // SDR window on HDR-ON output renders SDR controls and docks on the right edge.
    p.send_snapshot(&sdr_snapshot(true));
    let texts = p.element_texts();
    assert!(texts.iter().any(|t| t == "SDR White Level"));
    assert!(texts.iter().any(|t| t == "Highlight Boost"));
    let right_rect = p.surface.blur_rect().expect("visible blur_rect");
    assert_eq!(right_rect.width, 372);
    assert!(right_rect.x > 1400);

    // `[` flips dock to left edge, `]` flips back to right edge.
    p.press_key(Key::Text("[".to_owned()), Mods::default());
    let left_rect = p.surface.blur_rect().expect("left blur_rect");
    assert_eq!(left_rect.x, 16);
    p.press_key(Key::Text("]".to_owned()), Mods::default());
    assert!(p.surface.blur_rect().expect("right again").x > 1400);

    // Native HDR target + Advanced expand updates blur_rect height.
    p.send_snapshot(&hdr_snapshot(true));
    let collapsed = p.surface.blur_rect().expect("collapsed hdr");
    p.click_key("hdr-advanced-toggle");
    let expanded = p.surface.blur_rect().expect("expanded hdr");
    assert!(expanded.height > collapsed.height);
    assert!(
        p.element_texts()
            .iter()
            .any(|t| t == "Source MaxCLL Override")
    );

    // Switching to Display Output tab updates blur_rect cleanly.
    p.press_key(Key::Tab, Mods::default());
    assert_eq!(
        p.surface.inner.cpu_runtime().runtime().state.active_tab,
        HdrPopoverTab::Output
    );
    assert!(
        p.element_texts()
            .iter()
            .any(|t| t == "High Dynamic Range (HDR)")
    );
    assert_ne!(
        p.surface.blur_rect().expect("output tab").height,
        expanded.height
    );

    // Hidden panel clears blur_rect.
    p.surface.set_visible(false);
    assert_eq!(p.surface.blur_rect(), None);
}

#[test]
fn sdr_on_hdr_off_and_hdr_on_sdr_output_states_render_expected_banners_and_actions() {
    let mut p = TestPopover::new();
    p.send_snapshot(&sdr_snapshot(false));
    let texts = p.element_texts();
    assert!(texts.iter().any(|t| t == "HDR is off on DP-1"));
    assert!(texts.iter().any(|t| t == "Turn HDR On (DP-1)"));
    assert!(texts.iter().any(|t| t == "Open Display Settings"));

    p.click_key("hdr-btn-turn-on");
    let actions = p.take_actions();
    assert!(actions.contains(&ShellAction::SetOutputHdrEnabled {
        output_name: "DP-1".to_owned(),
        enabled: true,
    }));

    // Before the compositor confirms HDR ON, Open Display Settings remains accessible; verify on
    // a fresh SDR-on-HDR-OFF view as well.
    p.send_snapshot(&sdr_snapshot(false));
    p.click_key("hdr-btn-open-display-settings");
    let actions = p.take_actions();
    assert!(
        actions.contains(&ShellAction::HidePanel(HDR_POPOVER_SURFACE_ID.to_owned())),
        "expected HidePanel in {actions:?}"
    );
    assert!(
        actions.contains(&ShellAction::OpenSettings(Some(
            "displays#hdr:DP-1".to_owned()
        ))),
        "expected OpenSettings in {actions:?}"
    );

    // Native HDR window on HDR-OFF output keeps tone-mapping controls active with top banner.
    p.surface.set_visible(true);
    p.send_snapshot(&hdr_snapshot(false));
    let texts = p.element_texts();
    assert!(
        texts
            .iter()
            .any(|t| t.contains("is in SDR mode — tone-mapping HDR to SDR"))
    );
    assert!(texts.iter().any(|t| t == "Exposure Trim"));
    assert!(texts.iter().any(|t| t == "Tone Mapping"));
}

#[test]
fn inheriting_dialog_badge_save_availability_and_delete_guard() {
    let mut p = TestPopover::new();
    let mut snap = sdr_snapshot(true);
    snap.inherited_from_window_title = Some("Cyberpunk 2077".to_owned());
    snap.resolved_window.source = HdrRuleSource::SavedRule;
    snap.resolved_window.matched_rule_id = Some("app:parent".to_owned());
    snap.can_delete_saved_rule = false;
    snap.save_scope_availability = SaveScopeAvailability {
        app_global: false,
        app_output: false,
        window_global: true,
        window_output: true,
    };
    p.send_snapshot(&snap);

    let texts = p.element_texts();
    assert!(texts.iter().any(|t| t == "Inheriting from Cyberpunk 2077"));

    assert!(texts.iter().any(|t| t == "Saved for App •"));

    // Clicking disabled Delete Saved Rule emits nothing.
    p.take_actions();
    p.click_key("hdr-btn-delete-rule");
    let del_actions = p.take_actions();
    assert!(
        del_actions.is_empty(),
        "disabled Delete Saved Rule must emit no action, got {del_actions:?}"
    );

    // Open Save menu: app scopes disabled (shadowed), window scopes enabled.
    p.click_key("hdr-btn-save-toggle");
    p.click_key("hdr-save-app-global");
    let save_actions = p.take_actions();
    assert!(
        save_actions.is_empty(),
        "shadowed Save for App must emit no action, got {save_actions:?}"
    );
    assert!(
        p.element_texts()
            .iter()
            .any(|t| t.contains("Shadowed scope disabled"))
    );

    p.click_key("hdr-save-win-output");
    assert!(p.take_actions().contains(&ShellAction::SaveWindowHdr {
        window_id: 101,
        scope: "window".to_owned(),
        label: "Firefox".to_owned(),
        output_scoped: true,
    }));
}

#[test]
fn override_dot_click_and_backspace_send_clear_fields_patches() {
    let mut p = TestPopover::new();
    let mut snap = hdr_snapshot(true);
    snap.overridden_fields = OverriddenFieldMask {
        hdr_bits: HdrPatchField::ExposureEv.bit() | HdrPatchField::TargetPeakNits.bit(),
        ..OverriddenFieldMask::default()
    };
    snap.resolved_window.hdr.target_peak_nits = ClearableF32::Value(800.0);
    p.send_snapshot(&snap);

    // Clicking override dot sends clear_fields for ExposureEv.
    p.click_key("hdr-exposure-ev-override-dot");
    let actions = p.take_actions();
    assert!(actions.iter().any(|a| match a {
        ShellAction::SetWindowHdr {
            window_id: 202,
            patch_json,
        } => patch_json.contains("\"clear_fields\":[\"exposure-ev\"]"),
        _ => false,
    }));

    // Moving focus down to Target Peak and pressing Backspace sends clear_fields.
    p.press_key(Key::Down, Mods::default());
    p.press_key(Key::Backspace, Mods::default());
    let actions = p.take_actions();
    assert!(actions.iter().any(|a| match a {
        ShellAction::SetWindowHdr {
            window_id: 202,
            patch_json,
        } => patch_json.contains("\"clear_fields\":[\"target-peak-nits\"]"),
        _ => false,
    }));

    // Arrow adjustment with Shift (fine) and Ctrl (coarse) emits patches.
    p.press_key(Key::Up, Mods::default());
    p.press_key(
        Key::Right,
        Mods {
            shift: true,
            ..Mods::default()
        },
    );
    let fine = p
        .surface
        .inner
        .cpu_runtime()
        .runtime()
        .state
        .snapshot
        .resolved_window
        .hdr
        .exposure_ev;
    assert!((fine - 0.01).abs() < 0.001);
    p.press_key(
        Key::Right,
        Mods {
            ctrl: true,
            ..Mods::default()
        },
    );
    let coarse = p
        .surface
        .inner
        .cpu_runtime()
        .runtime()
        .state
        .snapshot
        .resolved_window
        .hdr
        .exposure_ev;
    assert!((coarse - 0.26).abs() < 0.001);
}

#[test]
fn empty_workspace_and_target_window_closing_switch_to_output_tab() {
    let mut p = TestPopover::new();
    let mut empty = sdr_snapshot(true);
    empty.target_window_id = None;
    empty.target_window_title.clear();
    empty.target_app_id.clear();
    p.send_snapshot(&empty);
    assert_eq!(
        p.surface.inner.cpu_runtime().runtime().state.active_tab,
        HdrPopoverTab::Output
    );
    assert!(p.element_texts().iter().any(|t| t == "No focused window"));

    // Reopen on a window, then push snapshot with target_window_id = None (window closed).
    let disp = p.surface.dispatcher.clone();
    p.surface
        .on_command("open", &["101".to_owned(), "DP-1".to_owned()], &disp)
        .expect("reopen on window");
    p.send_snapshot(&sdr_snapshot(true));
    assert_eq!(
        p.surface.inner.cpu_runtime().runtime().state.active_tab,
        HdrPopoverTab::Window
    );
    p.send_snapshot(&empty);
    assert_eq!(
        p.surface.inner.cpu_runtime().runtime().state.active_tab,
        HdrPopoverTab::Output
    );
    assert!(
        p.element_texts()
            .iter()
            .any(|t| t == "Target window closed")
    );
}

#[test]
fn hold_space_engages_swallows_repeats_and_clears_on_release_leave_and_hide() {
    let mut p = TestPopover::new();
    p.send_snapshot(&hdr_snapshot(true));
    p.take_actions();

    let disp = p.surface.dispatcher.clone();
    let space = KeyEvent::from(Key::Text(" ".to_owned()));

    assert!(p.surface.on_key(space.clone(), true, false, &disp));
    assert_eq!(
        p.take_actions(),
        vec![ShellAction::SetHdrAbCompare {
            window_id: 202,
            bypass: true,
        }]
    );

    // Repeat events are swallowed and produce zero extra actions.
    assert!(p.surface.on_key(space.clone(), true, true, &disp));
    assert!(p.surface.on_key(space.clone(), true, true, &disp));
    assert!(p.take_actions().is_empty());

    // Release clears A/B bypass.
    assert!(p.surface.on_key(space.clone(), false, false, &disp));
    assert_eq!(
        p.take_actions(),
        vec![ShellAction::SetHdrAbCompare {
            window_id: 202,
            bypass: false,
        }]
    );

    // on_keyboard_leave clears active A/B bypass.
    assert!(p.surface.on_key(space.clone(), true, false, &disp));
    p.take_actions();
    p.surface.on_keyboard_leave();
    assert_eq!(
        p.take_actions(),
        vec![ShellAction::SetHdrAbCompare {
            window_id: 202,
            bypass: false,
        }]
    );

    // set_visible(false) clears active A/B bypass.
    assert!(p.surface.on_key(space, true, false, &disp));
    p.take_actions();
    p.surface.set_visible(false);
    assert_eq!(
        p.take_actions(),
        vec![ShellAction::SetHdrAbCompare {
            window_id: 202,
            bypass: false,
        }]
    );
}

#[test]
fn inline_revert_banner_shortcuts_and_sdr_override_clear() {
    let mut p = TestPopover::new();
    let mut snap = sdr_snapshot(true);
    snap.resolved_window.sdr.inverse_tone_map = InverseToneMapMode::AutoHdr;
    snap.overridden_fields.sdr_bits = SdrPatchField::SdrWhiteNits.bit();
    snap.revert_pending = Some(HdrRevertPendingSnapshot {
        output_name: "DP-1".to_owned(),
        remaining_secs: 12,
        error_message: None,
    });
    p.send_snapshot(&snap);

    let texts = p.element_texts();
    assert!(
        texts
            .iter()
            .any(|t| t == "Keep HDR on DP-1? Reverting in 12s"),
        "expected output-qualified revert banner, got {texts:?}"
    );
    assert!(texts.iter().any(|t| t == "AutoHDR Strength"));

    p.click_key("hdr-btn-keep");
    assert!(p.take_actions().contains(&ShellAction::ConfirmOutputHdr {
        output_name: "DP-1".to_owned(),
        keep: true,
    }));

    p.click_key("hdr-btn-revert");
    assert!(p.take_actions().contains(&ShellAction::ConfirmOutputHdr {
        output_name: "DP-1".to_owned(),
        keep: false,
    }));

    // Ctrl+S saves for app; Ctrl+R resets window; Esc closes popover.
    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };
    p.press_key(Key::Command('s'), ctrl);
    assert!(p.take_actions().contains(&ShellAction::SaveWindowHdr {
        window_id: 101,
        scope: "app".to_owned(),
        label: "firefox".to_owned(),
        output_scoped: false,
    }));

    p.press_key(Key::Command('r'), ctrl);
    assert!(p.take_actions().contains(&ShellAction::ResetWindowHdr {
        window_id: 101,
        delete_saved: false,
    }));

    p.press_key(Key::Escape, Mods::default());
    assert!(
        p.take_actions()
            .contains(&ShellAction::HidePanel(HDR_POPOVER_SURFACE_ID.to_owned()))
    );
}

#[test]
fn theme_dark_light_and_roundness_update_card_corner_radius() {
    let hub = ServiceHub::offline();
    let mut p = TestPopover::new();
    p.send_snapshot(&sdr_snapshot(true));

    let _ = hub
        .apply_theme_toml("preset = \"nord\"\nroundness = 0\n")
        .expect("dark theme 0%");
    let ctx0 = SurfaceContext::new(
        HDR_POPOVER_SURFACE_ID,
        Arc::new(hub.snapshot()),
        None,
        (1920.0, 1080.0),
        1.0,
        true,
    );
    p.surface.on_context(&ctx0);
    p.step();
    assert_eq!(p.surface.blur_rect().expect("r0").corner_radius_px, 0);

    let _ = hub
        .apply_theme_toml("preset = \"nord\"\nroundness = 100\n")
        .expect("dark theme 100%");
    let ctx100 = SurfaceContext::new(
        HDR_POPOVER_SURFACE_ID,
        Arc::new(hub.snapshot()),
        None,
        (1920.0, 1080.0),
        1.0,
        true,
    );
    p.surface.on_context(&ctx100);
    p.step();
    let r100 = p.surface.blur_rect().expect("r100").corner_radius_px;
    // PanelStyle::from_look clamps requested radii to look.round(12.0) for visual parity with
    // StartMenu and other Kylver shell panels.
    assert_eq!(r100, 12);

    let _ = hub
        .apply_theme_toml("preset = \"kylver-light\"\nroundness = 200\n")
        .expect("light theme 200%");
    let ctx200 = SurfaceContext::new(
        HDR_POPOVER_SURFACE_ID,
        Arc::new(hub.snapshot()),
        None,
        (1920.0, 1080.0),
        1.0,
        true,
    );
    p.surface.on_context(&ctx200);
    p.step();
    let r200 = p.surface.blur_rect().expect("r200").corner_radius_px;
    assert_eq!(r200, 24);
    assert!(p.surface.inner.cpu_runtime().runtime().state.look.is_light);
    hub.stop();
}

#[test]
fn multi_output_revert_clear_preserves_sibling_and_720p_body_scrolls_within_blur_rect() {
    use kylver_tokens::hdr::{SdrEotfMode, SdrGamutMapping};

    let mut p = TestPopover::new();
    p.surface.set_viewport((1280.0, 720.0), 1.0);
    let mut snap = sdr_snapshot(true);
    snap.resolved_window.sdr.eotf = SdrEotfMode::Custom { gamma: 2.3 };
    snap.resolved_window.sdr.gamut_mapping = SdrGamutMapping::ExpandedP3;
    snap.resolved_window.sdr.inverse_tone_map = InverseToneMapMode::AutoHdr;
    snap.output_hdr_capable = false;
    snap.output_config.force_hdr_capable = false;
    p.send_snapshot(&snap);

    // Open Save menu on a tall SDR configuration at 1280x720; card and blur_rect stay clamped.
    p.click_key("hdr-btn-save-toggle");
    let max_h = (720.0 - HDR_POPOVER_TOP_OFFSET_PX - HDR_POPOVER_MARGIN_PX) as u32;
    let blur = p.surface.blur_rect().expect("720p blur_rect");
    assert!(
        blur.height <= max_h,
        "blur_rect height {} must fit within max_h {max_h}",
        blur.height
    );
    let card_rect = p
        .surface
        .inner
        .cpu_runtime()
        .runtime()
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("hdr-popover-card"))
        .expect("hdr-popover-card")
        .rect;
    assert!(
        card_rect[3] <= (max_h as f32) + 1.0,
        "card height {} must not exceed max_h {max_h}",
        card_rect[3]
    );
    assert!(
        p.surface
            .inner
            .cpu_runtime()
            .runtime()
            .elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("hdr-popover-body-scroll"))
    );

    // Revert countdown on DP-1 is not clobbered by a clear for DP-2, and 1 Hz ticks keep
    // measured_card_rect intact.
    let disp = p.surface.dispatcher.clone();
    p.surface
        .on_command(
            "revert-pending",
            &["DP-1".to_owned(), "12".to_owned(), String::new()],
            &disp,
        )
        .expect("DP-1 revert 12s");
    p.step();
    let measured_before_tick = p
        .surface
        .inner
        .cpu_runtime()
        .runtime()
        .state
        .measured_card_rect;
    assert!(measured_before_tick.is_some());

    p.surface
        .on_command(
            "revert-pending",
            &["DP-1".to_owned(), "11".to_owned(), String::new()],
            &disp,
        )
        .expect("DP-1 revert 11s");
    assert_eq!(
        p.surface
            .inner
            .cpu_runtime()
            .runtime()
            .state
            .measured_card_rect,
        measured_before_tick
    );

    p.surface
        .on_command(
            "revert-pending",
            &["DP-2".to_owned(), "0".to_owned(), String::new()],
            &disp,
        )
        .expect("DP-2 revert clear");
    assert_eq!(
        p.state()
            .snapshot
            .revert_pending
            .as_ref()
            .map(|r| (r.output_name.as_str(), r.remaining_secs)),
        Some(("DP-1", 11))
    );

    p.press_key(Key::Escape, Mods::default());
    p.press_key(Key::Tab, Mods::default());
    p.take_actions();
    p.click_key("hdr-output-enabled");
    assert!(p.take_actions().is_empty());
}

#[test]
fn hdr_popover_forwards_compact_when_hidden() {
    let mut p = TestPopover::new();
    p.send_snapshot(&sdr_snapshot(true));
    let _ = p.surface.take_ring_reattach();
    assert!(!p.surface.compact_when_hidden());

    let before = p.surface.ring_byte_size();
    p.surface.set_visible(false);
    assert!(p.surface.compact_when_hidden());
    assert!(p.surface.take_ring_reattach());
    assert!(p.surface.ring_byte_size() < before);
}

fn assert_rows_ordered_by_y(p: &TestPopover, rows: &[HdrControlRow], context: &str) {
    let ys: Vec<f32> = rows
        .iter()
        .map(|r| p.element_rect(r.element_key())[1])
        .collect();
    assert!(
        ys.windows(2).all(|w| w[0] < w[1]),
        "{context}: expected strictly increasing screen y order, got {ys:?}"
    );
}

fn assert_output_tab_traversal(p: &mut TestPopover, linked: bool) {
    let mut snap = sdr_snapshot(true);
    snap.output_config.link_desktop_to_sdr_default = linked;
    let disp = p.surface.dispatcher.clone();
    p.surface
        .on_command("open", &["0".to_owned(), "DP-1".to_owned()], &disp)
        .expect("open output tab");
    p.send_snapshot(&snap);

    let expected = p.state().visible_rows();
    assert_rows_ordered_by_y(p, &expected, &format!("output linked={linked}"));

    let mut forward = vec![p.state().focused_row.expect("initial focus")];
    for _ in 0..expected.len() {
        p.press_key(Key::Down, Mods::default());
        forward.push(p.state().focused_row.expect("down focus"));
    }
    assert_eq!(&forward[..expected.len()], expected.as_slice());
    assert_eq!(forward[expected.len()], expected[0]);

    let mut backward = Vec::new();
    for _ in 0..expected.len() {
        p.press_key(Key::Up, Mods::default());
        backward.push(p.state().focused_row.expect("up focus"));
    }
    let expected_rev: Vec<HdrControlRow> = expected.iter().copied().rev().collect();
    assert_eq!(backward, expected_rev);
}

#[test]
fn output_tab_keyboard_order_matches_screen_order_with_link_on_and_off() {
    let mut p = TestPopover::new();
    p.surface.set_viewport((800.0, 600.0), 1.0);
    assert_output_tab_traversal(&mut p, true);
    assert_output_tab_traversal(&mut p, false);

    // Reproduce #392: OutputDimmer -> Down -> LinkDesktopWhite -> Down -> DesktopWhite.
    let expected = p.state().visible_rows();
    let dimmer_idx = expected
        .iter()
        .position(|&r| r == HdrControlRow::OutputDimmer)
        .expect("OutputDimmer row");
    for _ in 0..dimmer_idx {
        p.press_key(Key::Down, Mods::default());
    }
    assert_eq!(p.state().focused_row, Some(HdrControlRow::OutputDimmer));
    p.press_key(Key::Down, Mods::default());
    assert_eq!(p.state().focused_row, Some(HdrControlRow::LinkDesktopWhite));
    p.press_key(Key::Down, Mods::default());
    assert_eq!(p.state().focused_row, Some(HdrControlRow::DesktopWhite));
}

#[test]
fn window_tabs_keyboard_order_matches_screen_order() {
    use kylver_tokens::hdr::{SdrEotfMode, SdrGamutMapping, ToneMapOperator};

    let mut p = TestPopover::new();
    p.surface.set_viewport((800.0, 600.0), 1.0);
    let disp = p.surface.dispatcher.clone();

    let mut hdr = hdr_snapshot(true);
    hdr.resolved_window.hdr.tone_map = ToneMapOperator::SplineRolloff;
    p.surface
        .on_command("open", &["202".to_owned(), "DP-1".to_owned()], &disp)
        .expect("open hdr tab");
    p.send_snapshot(&hdr);
    p.click_key("hdr-advanced-toggle");
    assert_rows_ordered_by_y(&p, &p.state().visible_rows(), "native hdr");

    let mut sdr = sdr_snapshot(true);
    sdr.resolved_window.sdr.eotf = SdrEotfMode::Custom { gamma: 2.3 };
    sdr.resolved_window.sdr.gamut_mapping = SdrGamutMapping::ExpandedP3;
    sdr.resolved_window.sdr.inverse_tone_map = InverseToneMapMode::AutoHdr;
    p.surface
        .on_command("open", &["101".to_owned(), "DP-1".to_owned()], &disp)
        .expect("open sdr tab");
    p.send_snapshot(&sdr);
    assert_rows_ordered_by_y(&p, &p.state().visible_rows(), "sdr");
}

#[test]
fn output_tab_focus_scrolls_allow_unverified_hdr_into_view_at_800x600() {
    let mut p = TestPopover::new();
    p.surface.set_viewport((800.0, 600.0), 1.0);
    let mut snap = sdr_snapshot(true);
    snap.output_config.link_desktop_to_sdr_default = false;
    let disp = p.surface.dispatcher.clone();
    p.surface
        .on_command("open", &["0".to_owned(), "DP-1".to_owned()], &disp)
        .expect("open output tab");
    p.send_snapshot(&snap);

    let rows = p.state().visible_rows();
    let target_idx = rows
        .iter()
        .position(|&r| r == HdrControlRow::ForceHdrCapable)
        .expect("ForceHdrCapable row");
    for _ in 0..target_idx {
        p.press_key(Key::Down, Mods::default());
    }
    assert_eq!(p.state().focused_row, Some(HdrControlRow::ForceHdrCapable));
    for _ in 0..20 {
        p.step();
    }

    let scroll = p.element_rect("hdr-popover-body-scroll");
    let target = p.element_rect(HdrControlRow::ForceHdrCapable.element_key());
    assert!(
        target[1] >= scroll[1] - 1.0 && target[1] + target[3] <= scroll[1] + scroll[3] + 1.0,
        "ForceHdrCapable {target:?} must be fully inside scroll viewport {scroll:?}"
    );
    assert!(
        target[1] + target[3] <= 600.0,
        "ForceHdrCapable {target:?} must fit inside 800x600 viewport"
    );

    // Wrap back to the top row and verify it scrolls back into view.
    p.press_key(Key::Down, Mods::default());
    assert_eq!(p.state().focused_row, Some(HdrControlRow::OutputHdrEnabled));
    for _ in 0..20 {
        p.step();
    }
    let first = p.element_rect(HdrControlRow::OutputHdrEnabled.element_key());
    let scroll = p.element_rect("hdr-popover-body-scroll");
    assert!(
        first[1] >= scroll[1] - 1.0 && first[1] + first[3] <= scroll[1] + scroll[3] + 1.0,
        "OutputHdrEnabled {first:?} must be inside scroll viewport {scroll:?}"
    );
}

#[test]
fn output_dimmer_slider_fits_and_reaches_both_endpoints_on_360px_viewport() {
    use kylver_tokens::hdr::{MAX_GLOBAL_HDR_SCALE, MIN_GLOBAL_HDR_SCALE};

    let mut p = TestPopover::new();
    p.surface.set_viewport((360.0, 640.0), 1.0);
    let mut snap = sdr_snapshot(true);
    snap.output_config.global_hdr_luminance_scale = MAX_GLOBAL_HDR_SCALE;
    let disp = p.surface.dispatcher.clone();
    p.surface
        .on_command("open", &["0".to_owned(), "DP-1".to_owned()], &disp)
        .expect("open output tab");
    p.send_snapshot(&snap);

    // Focus the dimmer row so its focus border is active too.
    p.press_key(Key::Down, Mods::default());
    assert_eq!(p.state().focused_row, Some(HdrControlRow::OutputDimmer));

    let card = p.element_rect("hdr-popover-card");
    let row = p.element_rect("hdr-output-dimmer-row");
    let track = p.element_rect("hdr-output-dimmer-track");
    let thumb_max = p.element_rect("hdr-output-dimmer-thumb");
    assert!(
        track[0] >= row[0] - 0.5 && track[0] + track[2] <= row[0] + row[2] + 0.5,
        "track {track:?} must fit inside row {row:?}"
    );
    assert!(
        thumb_max[0] >= track[0] - 0.5 && thumb_max[0] + thumb_max[2] <= track[0] + track[2] + 0.5,
        "max thumb {thumb_max:?} must fit inside track {track:?}"
    );
    assert!(
        thumb_max[0] + thumb_max[2] <= card[0] + card[2] + 0.5
            && thumb_max[0] + thumb_max[2] <= 360.0,
        "max thumb {thumb_max:?} must stay visible inside card {card:?} and 360px viewport"
    );

    // Drag to left endpoint (min) and verify value + thumb visibility.
    p.drag_slider_endpoint("hdr-output-dimmer-track", false);
    assert!(
        (p.state().snapshot.output_config.global_hdr_luminance_scale - MIN_GLOBAL_HDR_SCALE).abs()
            < 0.02
    );
    let thumb_min = p.element_rect("hdr-output-dimmer-thumb");
    assert!(
        thumb_min[0] >= track[0] - 0.5 && thumb_min[0] >= card[0] - 0.5,
        "min thumb {thumb_min:?} must stay visible inside track {track:?} and card {card:?}"
    );

    // Drag back to right endpoint (max) and verify value.
    p.drag_slider_endpoint("hdr-output-dimmer-track", true);
    assert!(
        (p.state().snapshot.output_config.global_hdr_luminance_scale - MAX_GLOBAL_HDR_SCALE).abs()
            < 0.02
    );
}

#[test]
fn reopening_hdr_popover_on_another_monitor_snaps_card_on_first_frame() {
    let mut p = TestPopover::new();
    let snap = sdr_snapshot(true);
    let disp = p.surface.dispatcher.clone();
    p.surface.set_visible(false);

    for (out_name, size, scale) in [
        ("DP-1", (1920.0, 1080.0), 1.0),
        ("DP-2", (2560.0, 1440.0), 1.0),
        ("eDP-1", (1280.0, 720.0), 1.5),
    ] {
        p.surface.set_viewport(size, scale);
        p.surface
            .on_command("open", &["0".to_owned(), out_name.to_owned()], &disp)
            .expect("open hdr popover");
        p.surface.set_visible(true);
        p.send_snapshot(&snap);

        let expected = p.state().card_rect();
        for key in ["hdr-popover-card-slot", "hdr-popover-card"] {
            let actual = p.element_rect(key);
            assert!(
                (actual[0] - expected.x).abs() <= 1.0
                    && (actual[1] - super::state::HDR_POPOVER_TOP_OFFSET_PX).abs() <= 1.0,
                "viewport {out_name} {size:?}@{scale}: {key} {actual:?} must open at ({}, {}) on frame 0",
                expected.x,
                super::state::HDR_POPOVER_TOP_OFFSET_PX
            );
        }

        p.surface.set_visible(false);
    }
}
