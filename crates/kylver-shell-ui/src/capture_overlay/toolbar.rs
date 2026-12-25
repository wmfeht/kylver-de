// SPDX-License-Identifier: MIT

use super::{CaptureOverlayState, CaptureTargetKind, TOOLBAR_BOTTOM_MARGIN, TOOLBAR_HEIGHT};
use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{PanelStyle, resolve_pill_radius};
use kylver_protocol::ipc::CaptureOverlayMode;
use kylver_shell_core::ShellAction;
use rune::{Color, Cursor, El, TextStyle, col, el, row, text};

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

    let bar = row()
        .key("capture-toolbar-pill")
        .h(TOOLBAR_HEIGHT)
        .px(10.0)
        .gap(6.0)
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
    let bar = toolbar.modes(bar);
    let bar = toolbar.targets(bar);
    let bar = toolbar.options(bar);
    let bar = bar
        .child(toolbar.capture_button())
        .child(toolbar.cancel_button());
    // Full-width flex wrapper centering the floating toolbar near the bottom edge.
    col()
        .key("capture-toolbar-anchor")
        .absolute(0.0, (vh - TOOLBAR_BOTTOM_MARGIN - TOOLBAR_HEIGHT).max(0.0))
        .w(vw)
        .items_center()
        .instant_changes()
        .child(bar)
}

impl Toolbar<'_> {
    fn modes(&self, bar: El) -> El {
        let look = &self.state.look;
        let accent = self.accent;
        let is_video = self.is_video;
        // Mode group: Screenshot | Video
        bar.child(self.button(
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
        .child(toolbar_divider(look))
    }

    fn targets(&self, mut bar: El) -> El {
        let state = self.state;
        let look = &state.look;
        let accent = self.accent;
        // Target group: Region | Window (hidden in overview) | Screen
        bar = bar.child(self.button(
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
            bar = bar.child(self.button(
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
        bar.child(self.button(
            Pill {
                key: "cap-target-screen",
                icon: IconName::Monitor,
                label: "Screen",
                active: state.target_kind == CaptureTargetKind::FullScreen,
                accent,
            },
            |s| s.set_target_kind(CaptureTargetKind::FullScreen),
        ))
        .child(toolbar_divider(look))
    }

    fn options(&self, bar: El) -> El {
        let state = self.state;
        let look = &state.look;
        let accent = self.accent;
        // Cursor toggle (available in both Photo and Video modes)
        let mut bar = bar.child(self.button(
            Pill {
                key: "cap-toggle-cursor",
                icon: IconName::Check,
                label: "Cursor",
                active: state.include_cursor,
                accent,
            },
            |s| s.include_cursor = !s.include_cursor,
        ));

        // Mode-specific toggles: Clipboard copy in Photo mode; System Audio, Mic & FPS in Video mode.
        if self.is_video {
            bar = self.video_options(bar);
        } else {
            bar = bar.child(self.button(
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

        bar.child(toolbar_divider(look))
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

fn toolbar_divider(look: &KylverLook) -> El {
    el().w(1.0)
        .h(20.0)
        .fill(look.kit.alpha(look.border_base, 0.75))
}
