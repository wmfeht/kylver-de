// SPDX-License-Identifier: MIT

use super::guidance::{render_fullscreen_banner, render_guidance_card, render_keycap};
use super::palette::{OverlayPalette, SWITCH_KNOB_D, SWITCH_TRACK_H, SWITCH_TRACK_W};
use super::{CaptureOverlayState, CaptureTargetKind, TOOLBAR_BOTTOM_MARGIN};
use kylver_kit::icons::{IconName, icon_el};
use kylver_protocol::ipc::CaptureOverlayMode;
use kylver_shell_core::ShellAction;
use rune::{Cursor, El, Spring, TextStyle, col, el, row, text};

const PANEL_MAX_WIDTH: f32 = 720.0;
const PANEL_EDGE_MARGIN: f32 = 16.0;
const STACK_TABS_WIDTH: f32 = 580.0;
const STACK_CONTROLS_WIDTH: f32 = 560.0;
const TAB_HEIGHT: f32 = 30.0;
const ACTION_HEIGHT: f32 = 34.0;
const PANEL_PAD_X: f32 = 22.0;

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
            .pt(22.0)
            .pb(20.0)
            .gap(18.0)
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
            .px(4.0)
            .py(4.0)
            .gap(3.0)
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
            .px(4.0)
            .py(4.0)
            .gap(3.0)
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
            .border_sides([0.0, 0.0, border_w, 0.0], border)
            .hover_fill(pal.hover_fill)
            .press_fill(pal.press_fill)
            .focusable(true)
            .focus_ring(2.0, 1.0, pal.focus_ring)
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
        btn
    }

    fn controls_row(&self) -> El {
        if !self.is_video {
            return row()
                .key("cap-controls-row")
                .w_full()
                .items_center()
                .child(self.switch_group());
        }
        if self.card_w < STACK_CONTROLS_WIDTH * self.scale {
            return col()
                .key("cap-controls-row")
                .w_full()
                .gap(10.0)
                .items_start()
                .child(self.switch_group())
                .child(self.fps_dropdown());
        }
        let state = self.state;
        row()
            .key("cap-controls-row")
            .w_full()
            .items_center()
            .justify_between()
            .gap(12.0)
            .child(self.cursor_switch())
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
            ))
            .child(self.fps_dropdown())
    }

    fn cursor_switch(&self) -> El {
        self.inline_switch(
            SwitchSpec {
                key: "cap-toggle-cursor",
                label: "Cursor",
                checked: self.state.include_cursor,
            },
            |s| s.include_cursor = !s.include_cursor,
        )
    }

    fn switch_group(&self) -> El {
        let state = self.state;
        let mut group = row()
            .items_center()
            .flex_wrap()
            .gap(20.0)
            .child(self.cursor_switch());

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
        let track_w = (SWITCH_TRACK_W * scale).round();
        let track_h = (SWITCH_TRACK_H * scale).round();
        let knob_d = (SWITCH_KNOB_D * scale).round();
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
            .focusable(true)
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
            .focusable(true)
            .focus_ring(2.0, 2.0, pal.focus_ring)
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
            .py(16.0)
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
            .focusable(true)
            .focus_ring(2.0, 2.0, pal.focus_ring)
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
            .motion(Spring::NONE)
            .instant_changes()
            .child(
                text(label)
                    .font(TextStyle::new(13.0 * scale, 600.0))
                    .color(fg)
                    .motion(Spring::NONE),
            );

        if enabled {
            btn.focusable(true)
                .focus_ring(2.0, 2.0, pal.focus_ring)
                .cursor(Cursor::Pointer)
                .on_press(|s: &mut CaptureOverlayState| {
                    s.commit_capture();
                })
        } else {
            btn.disabled(true)
                .focusable(false)
                .no_focus_ring()
                .cursor(Cursor::Default)
        }
    }
}

#[cfg(test)]
mod tests;
