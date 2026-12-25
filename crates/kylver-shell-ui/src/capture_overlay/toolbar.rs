// SPDX-License-Identifier: MIT

use super::{CaptureOverlayState, CaptureTargetKind, TOOLBAR_BOTTOM_MARGIN, TOOLBAR_HEIGHT};
use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{PanelStyle, resolve_pill_radius};
use kylver_protocol::ipc::CaptureOverlayMode;
use kylver_shell_core::ShellAction;
use rune::{Color, Cursor, El, TextStyle, col, el, row, text};

const TOOLBAR_STACKED_HEIGHT: f32 = 84.0;
const SINGLE_ROW_MIN_WIDTH: f32 = 940.0;
const CONTROL_GAP: f32 = 6.0;

pub(super) fn toolbar_height(viewport_w: f32) -> f32 {
    if viewport_w < SINGLE_ROW_MIN_WIDTH {
        TOOLBAR_STACKED_HEIGHT
    } else {
        TOOLBAR_HEIGHT
    }
}

struct Toolbar<'a> {
    state: &'a CaptureOverlayState,
    accent: Color,
    btn_r: f32,
    is_video: bool,
}

struct Pill {
    key: &'static str,
    icon: IconName,
    label: &'static str,
    active: bool,
    accent: Color,
}

pub(super) fn render_toolbar(state: &CaptureOverlayState, accent: Color) -> El {
    let (vw, vh) = state.viewport;
    let look = &state.look;
    let corner_radius = PanelStyle::default().corner_radius;
    let pill_r = resolve_pill_radius(10.0, corner_radius);
    let btn_r = resolve_pill_radius(7.0, corner_radius);
    let is_video = state.mode == CaptureOverlayMode::Video;
    let stacked = vw < SINGLE_ROW_MIN_WIDTH;
    let bar_h = toolbar_height(vw);

    let bar = row()
        .key("capture-toolbar-pill")
        .h(bar_h)
        .px(10.0)
        .gap(CONTROL_GAP)
        .items_center()
        .radius(pill_r)
        .fill(look.bg_overlay)
        .border(1.0, look.border_base)
        .cursor(Cursor::Default)
        .on_layout(|s: &mut CaptureOverlayState, rect: [f32; 4]| {
            s.toolbar_rect = Some(rect);
        })
        .instant_changes();

    let toolbar = Toolbar {
        state,
        accent,
        btn_r,
        is_video,
    };
    let bar = if stacked {
        let left = col()
            .gap(CONTROL_GAP)
            .child(toolbar.primary_controls())
            .child(toolbar.option_controls());
        bar.child(left)
            .child(toolbar_divider(look, 52.0))
            .child(toolbar.actions())
    } else {
        bar.child(toolbar.primary_controls())
            .child(toolbar_divider(look, 20.0))
            .child(toolbar.option_controls())
            .child(toolbar_divider(look, 20.0))
            .child(toolbar.actions())
    };
    // Full-width flex wrapper centering the floating toolbar near the bottom edge.
    col()
        .key("capture-toolbar-anchor")
        .absolute(0.0, (vh - TOOLBAR_BOTTOM_MARGIN - bar_h).max(0.0))
        .w(vw)
        .items_center()
        .instant_changes()
        .child(bar)
}

impl Toolbar<'_> {
    fn primary_controls(&self) -> El {
        let look = &self.state.look;
        row()
            .gap(CONTROL_GAP)
            .items_center()
            .child(self.modes())
            .child(toolbar_divider(look, 20.0))
            .child(self.targets())
    }

    fn modes(&self) -> El {
        let look = &self.state.look;
        let accent = self.accent;
        let is_video = self.is_video;
        row()
            .gap(CONTROL_GAP)
            .items_center()
            .child(self.button(
                Pill {
                    key: "cap-mode-shot",
                    icon: IconName::Camera,
                    label: "Photo",
                    active: !is_video,
                    accent,
                },
                |s| s.set_mode(CaptureOverlayMode::Screenshot),
            ))
            .child(self.button(
                Pill {
                    key: "cap-mode-video",
                    icon: IconName::Video,
                    label: "Video",
                    active: is_video,
                    accent: look.border_danger,
                },
                |s| s.set_mode(CaptureOverlayMode::Video),
            ))
    }

    fn targets(&self) -> El {
        let state = self.state;
        let accent = self.accent;
        let mut group = row().gap(CONTROL_GAP).items_center().child(self.button(
            Pill {
                key: "cap-target-region",
                icon: IconName::Crop,
                label: "Region",
                active: state.target_kind == CaptureTargetKind::Region,
                accent,
            },
            |s| s.set_target_kind(CaptureTargetKind::Region),
        ));
        if !state.overview_active {
            group = group.child(self.button(
                Pill {
                    key: "cap-target-window",
                    icon: IconName::AppWindow,
                    label: "Window",
                    active: state.target_kind == CaptureTargetKind::Window,
                    accent,
                },
                |s| s.set_target_kind(CaptureTargetKind::Window),
            ));
        }
        group.child(self.button(
            Pill {
                key: "cap-target-screen",
                icon: IconName::Monitor,
                label: "Screen",
                active: state.target_kind == CaptureTargetKind::FullScreen,
                accent,
            },
            |s| s.set_target_kind(CaptureTargetKind::FullScreen),
        ))
    }

    fn option_controls(&self) -> El {
        let state = self.state;
        let accent = self.accent;
        let mut group = row().gap(CONTROL_GAP).items_center().child(self.button(
            Pill {
                key: "cap-toggle-cursor",
                icon: IconName::Check,
                label: "Cursor",
                active: state.include_cursor,
                accent,
            },
            |s| s.include_cursor = !s.include_cursor,
        ));

        if self.is_video {
            group = self.video_options(group);
        } else {
            group = group.child(self.button(
                Pill {
                    key: "cap-toggle-clipboard",
                    icon: IconName::Copy,
                    label: "Clipboard",
                    active: state.copy_to_clipboard,
                    accent,
                },
                CaptureOverlayState::toggle_clipboard,
            ));
        }
        group
    }

    fn actions(&self) -> El {
        row()
            .gap(CONTROL_GAP)
            .items_center()
            .child(self.capture_button())
            .child(self.cancel_button())
    }

    fn video_options(&self, bar: El) -> El {
        let state = self.state;
        let accent = self.accent;
        let sys_on = state.system_audio_enabled();
        let mic_on = state.mic_audio_enabled();
        bar.child(self.button(
            Pill {
                key: "cap-toggle-sys-audio",
                icon: if sys_on {
                    IconName::Volume
                } else {
                    IconName::VolumeMute
                },
                label: "System",
                active: sys_on,
                accent,
            },
            CaptureOverlayState::toggle_system_audio,
        ))
        .child(self.button(
            Pill {
                key: "cap-toggle-mic",
                icon: if mic_on {
                    IconName::Mic
                } else {
                    IconName::MicOff
                },
                label: "Mic",
                active: mic_on,
                accent,
            },
            CaptureOverlayState::toggle_mic_audio,
        ))
        .child(self.button(
            Pill {
                key: "cap-toggle-fps",
                icon: IconName::Activity,
                label: if state.fps >= 60 { "60 FPS" } else { "30 FPS" },
                active: state.fps >= 60,
                accent,
            },
            CaptureOverlayState::toggle_fps,
        ))
    }

    fn capture_button(&self) -> El {
        let is_video = self.is_video;
        let look = &self.state.look;
        // Primary CTA (Capture / Record)
        let cta_label = if is_video { "Record" } else { "Capture" };
        let cta_icon = if is_video {
            IconName::Video
        } else {
            IconName::Camera
        };
        let cta_fg = look.text_strong;
        let btn = row()
            .key("cap-cta-go")
            .role("button")
            .label(cta_label)
            .h(32.0)
            .px(12.0)
            .gap(6.0)
            .items_center()
            .radius(self.btn_r)
            .fill(self.accent)
            .child(icon_el(cta_icon, 14.0, cta_fg))
            .child(
                text(cta_label)
                    .font(TextStyle::new(12.5, 600.0))
                    .color(cta_fg),
            );
        if self.state.can_commit() {
            btn.cursor(Cursor::Pointer)
                .on_press(|s: &mut CaptureOverlayState| {
                    s.commit_capture();
                })
        } else {
            btn.disabled(true).opacity(0.4).cursor(Cursor::Default)
        }
    }

    fn cancel_button(&self) -> El {
        let look = &self.state.look;
        el().key("cap-cancel")
            .role("button")
            .label("Cancel capture")
            .size(30.0, 30.0)
            .items_center()
            .justify_center()
            .radius(self.btn_r)
            .hover_fill(look.kit.c.hover)
            .press_fill(look.kit.c.pressed)
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut CaptureOverlayState| {
                s.push_action(ShellAction::CloseCaptureOverlay);
            })
            .child(icon_el(IconName::Close, 14.0, look.text_muted))
    }

    fn button(&self, pill: Pill, on_click: impl Fn(&mut CaptureOverlayState) + 'static) -> El {
        let Pill {
            key,
            icon,
            label,
            active,
            accent: active_accent,
        } = pill;
        let look = &self.state.look;
        let fg = if active {
            look.text_strong
        } else {
            look.text_muted
        };
        let fill = if active {
            look.kit.alpha(active_accent, 0.22)
        } else {
            Color::TRANSPARENT
        };
        let border = if active {
            look.kit.alpha(active_accent, 0.72)
        } else {
            Color::TRANSPARENT
        };

        row()
            .key(key)
            .role("button")
            .label(label)
            .h(30.0)
            .px(9.0)
            .gap(5.0)
            .items_center()
            .radius(self.btn_r)
            .fill(fill)
            .border(1.0, border)
            .hover_fill(look.kit.c.hover)
            .press_fill(look.kit.c.pressed)
            .cursor(Cursor::Pointer)
            .on_press(on_click)
            .child(icon_el(icon, 13.0, if active { active_accent } else { fg }))
            .child(text(label).font(TextStyle::new(12.0, 500.0)).color(fg))
    }
}

fn toolbar_divider(look: &KylverLook, height: f32) -> El {
    el().w(1.0)
        .h(height)
        .fill(look.kit.alpha(look.border_base, 0.75))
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
        keys.extend(["cap-cta-go", "cap-cancel"]);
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
    fn toolbar_contains_every_control_across_viewports_modes_and_targets() {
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
                    assert_toolbar_layout(mode, target, viewport, false);
                    assert_toolbar_layout(mode, target, viewport, true);
                }
            }
        }
    }

    fn assert_toolbar_layout(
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
        assert!(
            (pill[1] + pill[3] - (vh - TOOLBAR_BOTTOM_MARGIN)).abs() < 0.5,
            "pill bottom misaligned ({ctx}): {pill:?}"
        );

        let rects: Vec<(&str, [f32; 4])> = expected_keys(mode, overview)
            .into_iter()
            .map(|k| (k, find_rect(&elems, k)))
            .collect();
        for &(key, rect) in &rects {
            assert_contained(pill, rect, &format!("{key} in pill ({ctx})"));
            assert_contained(vp, rect, &format!("{key} in viewport ({ctx})"));
        }
        assert_no_overlaps(&rects, &ctx);
        assert_row_arrangement(&elems, pill, vw, &ctx);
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

    fn assert_row_arrangement(elems: &[ElementInfo], pill: [f32; 4], vw: f32, ctx: &str) {
        let shot = find_rect(elems, "cap-mode-shot");
        let cursor = find_rect(elems, "cap-toggle-cursor");
        let cta = find_rect(elems, "cap-cta-go");
        let cancel = find_rect(elems, "cap-cancel");
        assert!(
            cta[0] + cta[2] <= cancel[0] + 0.1,
            "primary action must precede cancel ({ctx})"
        );
        if vw >= SINGLE_ROW_MIN_WIDTH {
            assert!((pill[3] - TOOLBAR_HEIGHT).abs() < 0.5);
            assert!((cursor[1] - shot[1]).abs() < 0.5);
            return;
        }
        assert!((pill[3] - TOOLBAR_STACKED_HEIGHT).abs() < 0.5);
        assert!(
            cursor[1] >= shot[1] + shot[3] - 0.1,
            "options must sit in second row below modes ({ctx})"
        );
        let screen = find_rect(elems, "cap-target-screen");
        assert!(
            cta[0] >= screen[0] + screen[2],
            "actions must reserve trailing column ({ctx})"
        );
    }

    #[test]
    fn narrow_toolbar_primary_and_cancel_buttons_are_clickable() {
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
    fn fallback_toolbar_hit_box_matches_stacked_and_single_row_heights() {
        let mut narrow = CaptureOverlayState {
            viewport: (640.0, 480.0),
            ..CaptureOverlayState::default()
        };
        assert_eq!(toolbar_height(narrow.viewport.0), TOOLBAR_STACKED_HEIGHT);
        assert!(narrow.is_over_toolbar(320.0, 480.0 - TOOLBAR_BOTTOM_MARGIN - 76.0));
        assert!(!narrow.is_over_toolbar(320.0, 480.0 - TOOLBAR_BOTTOM_MARGIN - 100.0));

        narrow.viewport = (1280.0, 720.0);
        assert_eq!(toolbar_height(narrow.viewport.0), TOOLBAR_HEIGHT);
        assert!(narrow.is_over_toolbar(640.0, 720.0 - TOOLBAR_BOTTOM_MARGIN - 24.0));
        assert!(!narrow.is_over_toolbar(640.0, 720.0 - TOOLBAR_BOTTOM_MARGIN - 76.0));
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

    fn click_rect(overlay: &mut CaptureOverlay, rect: [f32; 4]) {
        let (x, y) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
        overlay.on_pointer_move(x, y);
        overlay.on_pointer_button(x, y, PointerButton::Primary, true);
        overlay.on_pointer_button(x, y, PointerButton::Primary, false);
        step_overlay(overlay);
    }
}
