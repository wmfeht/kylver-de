// SPDX-License-Identifier: MIT

use super::guidance::{render_fullscreen_banner, render_guidance_card, render_keycap};
use super::palette::OverlayPalette;
use super::{CaptureOverlayState, CaptureTargetKind, TOOLBAR_BOTTOM_MARGIN};
use kylver_kit::icons::{IconName, icon_el};
use kylver_protocol::ipc::CaptureOverlayMode;
use kylver_shell_core::ShellAction;
use rune::{Cursor, El, TextStyle, col, el, row, text};

const PANEL_MAX_WIDTH: f32 = 720.0;
const PANEL_EDGE_MARGIN: f32 = 16.0;
const STACK_TABS_WIDTH: f32 = 580.0;
const STACK_CONTROLS_WIDTH: f32 = 560.0;
const TAB_HEIGHT: f32 = 30.0;
const ACTION_HEIGHT: f32 = 34.0;
const PANEL_PAD_X: f32 = 20.0;

struct PanelView<'a> {
    state: &'a CaptureOverlayState,
    pal: &'a OverlayPalette,
    scale: f32,
    card_w: f32,
    is_video: bool,
}

struct TabSpec {
    key: &'static str,
    icon: IconName,
    label: &'static str,
    keycap: Option<&'static str>,
    active: bool,
}

struct SwitchSpec {
    key: &'static str,
    label: &'static str,
    checked: bool,
}

pub(super) fn render_panel(state: &CaptureOverlayState, pal: &OverlayPalette, scale: f32) -> El {
    let available_w = (state.viewport.0 - PANEL_EDGE_MARGIN * 2.0).max(260.0);
    let view = PanelView {
        state,
        pal,
        scale,
        card_w: (PANEL_MAX_WIDTH * scale.max(1.0)).min(available_w),
        is_video: state.mode == CaptureOverlayMode::Video,
    };
    view.render()
}

impl PanelView<'_> {
    fn render(&self) -> El {
        let (vw, vh) = self.state.viewport;
        let centered = self.state.shows_guidance_card();
        let mut body = col()
            .w_full()
            .px(PANEL_PAD_X)
            .pt(18.0)
            .pb(16.0)
            .gap(14.0)
            .child(self.tabs_row());

        if centered {
            body = body.child(render_guidance_card(self.state, self.pal, self.scale));
        } else if self.state.target_kind == CaptureTargetKind::FullScreen {
            body = body.child(render_fullscreen_banner(self.state, self.pal, self.scale));
        }
        body = body.child(self.controls_row());

        let card = col()
            .key("capture-toolbar-pill")
            .w(self.card_w)
            .radius(self.pal.panel_r)
            .fill(self.pal.panel_bg)
            .border(1.0, self.pal.panel_border)
            .clip_rounded(self.pal.panel_r)
            .hit()
            .cursor(Cursor::Default)
            .on_layout(|s: &mut CaptureOverlayState, rect: [f32; 4]| {
                s.toolbar_rect = Some(rect);
            })
            .instant_changes()
            .child(body)
            .child(el().w_full().h(1.0).fill(self.pal.divider))
            .child(self.footer_row());

        let anchor = col()
            .key("capture-toolbar-anchor")
            .absolute(0.0, 0.0)
            .w(vw)
            .h(vh)
            .items_center()
            .instant_changes();
        let anchor = if centered {
            anchor.justify_center()
        } else {
            anchor.justify_end().pb(TOOLBAR_BOTTOM_MARGIN)
        };
        anchor.child(card)
    }

    fn tabs_row(&self) -> El {
        let modes = self.mode_group();
        let targets = self.target_group();
        if self.card_w < STACK_TABS_WIDTH * self.scale {
            col()
                .key("cap-tabs-row")
                .w_full()
                .gap(8.0)
                .items_start()
                .child(modes)
                .child(targets)
        } else {
            row()
                .key("cap-tabs-row")
                .w_full()
                .items_center()
                .justify_between()
                .gap(10.0)
                .child(modes)
                .child(targets)
        }
    }

    fn mode_group(&self) -> El {
        row()
            .key("cap-mode-group")
            .px(3.0)
            .py(3.0)
            .gap(2.0)
            .items_center()
            .radius(self.pal.well_r)
            .fill(self.pal.well_bg)
            .child(self.tab(
                TabSpec {
                    key: "cap-mode-shot",
                    icon: IconName::Camera,
                    label: "Photo",
                    keycap: None,
                    active: !self.is_video,
                },
                |s| s.set_mode(CaptureOverlayMode::Screenshot),
            ))
            .child(self.tab(
                TabSpec {
                    key: "cap-mode-video",
                    icon: IconName::Video,
                    label: "Video",
                    keycap: None,
                    active: self.is_video,
                },
                |s| s.set_mode(CaptureOverlayMode::Video),
            ))
    }

    fn target_group(&self) -> El {
        let state = self.state;
        let mut group = row()
            .key("cap-target-group")
            .px(3.0)
            .py(3.0)
            .gap(2.0)
            .items_center()
            .flex_wrap()
            .radius(self.pal.well_r)
            .fill(self.pal.well_bg)
            .child(self.tab(
                TabSpec {
                    key: "cap-target-region",
                    icon: IconName::SquareDashed,
                    label: "Region",
                    keycap: Some("1"),
                    active: state.target_kind == CaptureTargetKind::Region,
                },
                |s| s.set_target_kind(CaptureTargetKind::Region),
            ));

        if !state.overview_active {
            group = group.child(self.tab(
                TabSpec {
                    key: "cap-target-window",
                    icon: IconName::AppWindow,
                    label: "Window",
                    keycap: Some("2"),
                    active: state.target_kind == CaptureTargetKind::Window,
                },
                |s| s.set_target_kind(CaptureTargetKind::Window),
            ));
        }

        group.child(self.tab(
            TabSpec {
                key: "cap-target-screen",
                icon: IconName::Monitor,
                label: "Screen",
                keycap: Some("3"),
                active: state.target_kind == CaptureTargetKind::FullScreen,
            },
            |s| s.set_target_kind(CaptureTargetKind::FullScreen),
        ))
    }

    fn tab(&self, spec: TabSpec, on_click: impl Fn(&mut CaptureOverlayState) + 'static) -> El {
        let pal = self.pal;
        let scale = self.scale;
        let tab_h = (TAB_HEIGHT * scale).round();
        let (fg, fill, border_w, border) = pal.tab_colors(spec.active);
        let weight = if spec.active { 600.0 } else { 500.0 };

        let mut btn = row()
            .key(spec.key)
            .role("button")
            .label(spec.label)
            .h(tab_h)
            .px(12.0)
            .gap(6.0)
            .items_center()
            .radius(pal.btn_r)
            .fill(fill)
            .border(border_w, border)
            .hover_fill(pal.hover_fill)
            .press_fill(pal.press_fill)
            .focus_ring(2.0, -2.0, pal.focus_ring)
            .cursor(Cursor::Pointer)
            .on_press(on_click)
            .child(icon_el(spec.icon, (14.0 * scale).round(), fg))
            .child(
                text(spec.label)
                    .font(TextStyle::new(12.5 * scale, weight))
                    .color(fg),
            );

        if let Some(cap) = spec.keycap {
            btn = btn.child(render_keycap(pal, scale, cap));
        }
        // In square mode mirror the mockup's crisp 2px bottom edge indicator.
        if spec.active && pal.btn_r <= 0.0 {
            btn = btn.child(
                el().absolute(0.0, tab_h - 2.0)
                    .w_full()
                    .h(2.0)
                    .fill(pal.active_tab_border),
            );
        }
        btn
    }

    fn controls_row(&self) -> El {
        let switches = self.switch_group();
        if !self.is_video {
            return row()
                .key("cap-controls-row")
                .w_full()
                .items_center()
                .child(switches);
        }
        let fps = self.fps_dropdown();
        if self.card_w < STACK_CONTROLS_WIDTH * self.scale {
            col()
                .key("cap-controls-row")
                .w_full()
                .gap(10.0)
                .items_start()
                .child(switches)
                .child(fps)
        } else {
            row()
                .key("cap-controls-row")
                .w_full()
                .items_center()
                .justify_between()
                .gap(12.0)
                .child(switches)
                .child(fps)
        }
    }

    fn switch_group(&self) -> El {
        let state = self.state;
        let mut group = row()
            .items_center()
            .flex_wrap()
            .gap(20.0)
            .child(self.inline_switch(
                SwitchSpec {
                    key: "cap-toggle-cursor",
                    label: "Cursor",
                    checked: state.include_cursor,
                },
                |s| s.include_cursor = !s.include_cursor,
            ));

        if self.is_video {
            group = group
                .child(self.inline_switch(
                    SwitchSpec {
                        key: "cap-toggle-sys-audio",
                        label: "System audio",
                        checked: state.system_audio_enabled(),
                    },
                    CaptureOverlayState::toggle_system_audio,
                ))
                .child(self.inline_switch(
                    SwitchSpec {
                        key: "cap-toggle-mic",
                        label: "Mic",
                        checked: state.mic_audio_enabled(),
                    },
                    CaptureOverlayState::toggle_mic_audio,
                ));
        } else {
            group = group.child(self.inline_switch(
                SwitchSpec {
                    key: "cap-toggle-clipboard",
                    label: "Clipboard",
                    checked: state.copy_to_clipboard,
                },
                CaptureOverlayState::toggle_clipboard,
            ));
        }
        group
    }

    fn inline_switch(
        &self,
        spec: SwitchSpec,
        on_toggle: impl Fn(&mut CaptureOverlayState) + 'static,
    ) -> El {
        let pal = self.pal;
        let scale = self.scale;
        let track_w = (36.0 * scale).round();
        let track_h = (20.0 * scale).round();
        let knob_d = (14.0 * scale).round();
        let pad = (track_h - knob_d) * 0.5;
        let knob_x = if spec.checked {
            track_w - knob_d - pad
        } else {
            pad
        };
        let (track_fill, track_border, knob_fill) = pal.switch_colors(spec.checked);

        let pill = el()
            .size(track_w, track_h)
            .radius(pal.switch_track_r)
            .fill(track_fill)
            .border(1.0, track_border)
            .child(
                el().absolute(knob_x, pad)
                    .size(knob_d, knob_d)
                    .radius(pal.switch_knob_r)
                    .fill(knob_fill),
            );

        row()
            .key(spec.key)
            .role("switch")
            .label(spec.label)
            .checked(spec.checked)
            .h((30.0 * scale).round())
            .gap(10.0)
            .items_center()
            .radius(pal.btn_r)
            .focus_ring(2.0, 2.0, pal.focus_ring)
            .cursor(Cursor::Pointer)
            .on_press(on_toggle)
            .child(
                text(spec.label)
                    .font(TextStyle::new(12.5 * scale, 500.0))
                    .color(pal.heading),
            )
            .child(pill)
    }

    fn fps_dropdown(&self) -> El {
        let pal = self.pal;
        let scale = self.scale;
        let label = if self.state.fps >= 60 {
            "60 FPS"
        } else {
            "30 FPS"
        };

        row()
            .key("cap-toggle-fps")
            .role("button")
            .label(label)
            .h((32.0 * scale).round())
            .px(12.0)
            .gap(10.0)
            .items_center()
            .radius(pal.btn_r)
            .fill(pal.dropdown_bg)
            .border(1.0, pal.dropdown_border)
            .hover_fill(pal.hover_fill)
            .press_fill(pal.press_fill)
            .focus_ring(2.0, -2.0, pal.focus_ring)
            .cursor(Cursor::Pointer)
            .on_press(CaptureOverlayState::toggle_fps)
            .child(
                text(label)
                    .font(TextStyle::new(12.5 * scale, 500.0))
                    .color(pal.dropdown_ink),
            )
            .child(icon_el(
                IconName::ChevronDown,
                (14.0 * scale).round(),
                pal.dropdown_ink,
            ))
    }

    fn footer_row(&self) -> El {
        row()
            .key("cap-footer-row")
            .w_full()
            .px(PANEL_PAD_X)
            .py(12.0)
            .gap(10.0)
            .flex_wrap()
            .items_center()
            .justify_end()
            .fill(self.pal.footer_bg)
            .child(self.cancel_button())
            .child(self.cta_button())
    }

    fn cancel_button(&self) -> El {
        let pal = self.pal;
        let scale = self.scale;

        row()
            .key("cap-cancel")
            .role("button")
            .label("Cancel capture")
            .h((ACTION_HEIGHT * scale).round())
            .px(12.0)
            .gap(8.0)
            .items_center()
            .radius(pal.btn_r)
            .fill(pal.cancel_bg)
            .border(1.0, pal.cancel_border)
            .hover_fill(pal.hover_fill)
            .press_fill(pal.press_fill)
            .focus_ring(2.0, -2.0, pal.focus_ring)
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut CaptureOverlayState| {
                s.push_action(ShellAction::CloseCaptureOverlay);
            })
            .child(
                text("Cancel")
                    .font(TextStyle::new(13.0 * scale, 600.0))
                    .color(pal.cancel_ink),
            )
            .child(render_keycap(pal, scale, "Esc"))
    }

    fn cta_label(&self) -> &'static str {
        match (self.is_video, self.state.target_kind) {
            (true, CaptureTargetKind::Region) => "Record region",
            (false, CaptureTargetKind::Region) => "Capture region",
            (true, CaptureTargetKind::Window) => "Record window",
            (false, CaptureTargetKind::Window) => "Capture window",
            (true, CaptureTargetKind::FullScreen) => "Record screen",
            (false, CaptureTargetKind::FullScreen) => "Capture screen",
        }
    }

    fn cta_button(&self) -> El {
        let pal = self.pal;
        let scale = self.scale;
        let label = self.cta_label();
        let enabled = self.state.can_commit();

        let (fill, border, fg) = if enabled {
            (pal.cta_bg, pal.cta_bg, pal.cta_ink)
        } else {
            (
                pal.cta_disabled_bg,
                pal.cta_disabled_border,
                pal.cta_disabled_ink,
            )
        };

        let btn = row()
            .key("cap-cta-go")
            .role("button")
            .label(label)
            .h((ACTION_HEIGHT * scale).round())
            .px(16.0)
            .items_center()
            .justify_center()
            .radius(pal.btn_r)
            .fill(fill)
            .border(1.0, border)
            .child(
                text(label)
                    .font(TextStyle::new(13.0 * scale, 600.0))
                    .color(fg),
            );

        if enabled {
            btn.focus_ring(2.0, 2.0, pal.focus_ring)
                .cursor(Cursor::Pointer)
                .on_press(|s: &mut CaptureOverlayState| {
                    s.commit_capture();
                })
        } else {
            btn.disabled(true).no_focus_ring().cursor(Cursor::Default)
        }
    }
}

#[cfg(test)]
mod tests {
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
        let (mut overlay, rx) =
            open_overlay_at(mode, CaptureTargetKind::FullScreen, viewport, false);
        let elems = overlay.inner.cpu_runtime().runtime().elements();
        let cta = find_rect(&elems, "cap-cta-go");
        click_rect(&mut overlay, cta);
        let actions: Vec<ShellAction> = rx.try_iter().collect();
        assert_eq!(actions.len(), 2, "{mode:?}@{viewport:?}: {actions:?}");
        assert_eq!(actions[0], ShellAction::CloseCaptureOverlay);
        assert_capture_action(&actions[1], mode);

        let (mut overlay, rx) =
            open_overlay_at(mode, CaptureTargetKind::FullScreen, viewport, false);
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

    fn click_rect(overlay: &mut CaptureOverlay, rect: [f32; 4]) {
        let (x, y) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
        overlay.on_pointer_move(x, y);
        overlay.on_pointer_button(x, y, PointerButton::Primary, true);
        overlay.on_pointer_button(x, y, PointerButton::Primary, false);
        step_overlay(overlay);
    }
}
