// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use kylver_services::{AudioDevice, AudioStreamDirection};
use rune::{Color, Cursor, El, Tx, col, el, row, text};

use crate::controls::{
    action_button, card_surface, icon_button, readable_status_ink, row_desc_font, row_title_font,
    small_medium_font,
};
use crate::state::SettingsState;

pub(super) const AUDIO_SLIDER_WIDTH: f32 = 200.0;
pub(super) const AUDIO_SLIDER_NARROW_WIDTH: f32 = 160.0;
pub(super) const AUDIO_READOUT_WIDTH: f32 = 54.0;
pub(super) const AUDIO_ACTION_SLOT_WIDTH: f32 = 104.0;
pub(super) const AUDIO_PICKER_WIDTH: f32 = 240.0;
pub(super) const AUDIO_CONTROL_GAP: f32 = 12.0;
pub(super) const AUDIO_SLOT_GAP: f32 = 14.0;
pub(super) const AUDIO_NARROW_BREAKPOINT: f32 = 460.0;
const AUDIO_ROW_MIN_COPY_WIDE: f32 = 190.0;
const AUDIO_ROW_MIN_COPY_COMPACT: f32 = 160.0;

#[derive(Clone, Copy, Debug)]
pub(super) struct AudioLayout {
    pub compact: bool,
    pub slider_width: f32,
    pub picker_width: f32,
    pub align_meter_slot: bool,
}

impl AudioLayout {
    pub(super) fn for_viewport(compact: bool, content_width: f32) -> Self {
        let safe_w = if content_width.is_finite() {
            content_width.max(240.0)
        } else {
            AUDIO_PICKER_WIDTH * 3.0
        };
        let align_meter_slot = safe_w >= AUDIO_NARROW_BREAKPOINT;
        let slider_width = if align_meter_slot {
            AUDIO_SLIDER_WIDTH
        } else {
            AUDIO_SLIDER_NARROW_WIDTH
        };
        let picker_width = if compact {
            (safe_w - 36.0).clamp(160.0, AUDIO_PICKER_WIDTH)
        } else {
            AUDIO_PICKER_WIDTH
        };
        Self {
            compact,
            slider_width,
            picker_width,
            align_meter_slot,
        }
    }
}

pub(super) struct AudioRowSpec<'a> {
    pub key: &'a str,
    pub title: String,
    pub description: &'a str,
    pub leading_icon: Option<(IconName, Color)>,
    pub title_color: Option<Color>,
    pub disabled: bool,
    pub compact: bool,
}

pub(super) fn warning_ink(look: &KylverLook) -> Color {
    readable_status_ink(look, card_surface(look), look.kit.c.warning.fg)
}

pub(super) fn danger_ink(look: &KylverLook) -> Color {
    readable_status_ink(look, card_surface(look), look.kit.c.danger.fg)
}

pub(super) fn audio_row(look: &KylverLook, spec: AudioRowSpec<'_>, control: El) -> El {
    let c = &look.kit.c;
    let title_color = spec.title_color.unwrap_or(c.text_base);
    let mut text_block = col().grow(1.0).shrink().min_w(0.0).gap(3.0).child(
        text(spec.title)
            .key(format!("settings-row-title-{}", spec.key))
            .font(row_title_font(look))
            .color(title_color)
            .shrink()
            .min_w(0.0)
            .truncate(),
    );
    if !spec.description.is_empty() {
        text_block = text_block.child(
            text(spec.description.to_owned())
                .font(row_desc_font(look))
                .color(c.text_muted)
                .wrap(),
        );
    }

    let min_copy = if spec.compact {
        AUDIO_ROW_MIN_COPY_COMPACT
    } else {
        AUDIO_ROW_MIN_COPY_WIDE
    };
    let mut copy = if let Some((icon, color)) = spec.leading_icon {
        row()
            .grow(1.0)
            .shrink()
            .min_w(min_copy)
            .gap(look.space.sm)
            .items_start()
            .child(
                row()
                    .h(row_title_font(look).line_height.max(16.0))
                    .items_center()
                    .child(look.icon_el(icon, 15.0, color)),
            )
            .child(text_block)
    } else {
        text_block.min_w(min_copy)
    };
    if spec.disabled {
        copy = copy.layer_opacity(crate::controls::DISABLED_OPACITY);
    }

    row()
        .key(format!("settings-row-{}", spec.key))
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(15.0)
        .flex_wrap()
        .gaps(10.0, look.space.xl)
        .items_center()
        .child(copy)
        .child(control)
}

pub(super) fn action_slot(control: El) -> El {
    row()
        .w(AUDIO_ACTION_SLOT_WIDTH)
        .justify_end()
        .items_center()
        .child(control)
}

pub(super) fn action_slot_spacer() -> El {
    el().w(AUDIO_ACTION_SLOT_WIDTH).h(1.0).a11y_hidden()
}

pub(super) fn device_mute_slot(
    look: &KylverLook,
    device: &AudioDevice,
    is_output: bool,
    on_toggle: impl Fn(&mut SettingsState, &mut Tx) + 'static,
) -> El {
    let key = if is_output {
        format!("audio-output-mute-{}", device.id)
    } else {
        format!("audio-input-mute-{}", device.id)
    };
    let btn = if device.muted {
        let icon = if is_output {
            IconName::Volume
        } else {
            IconName::Mic
        };
        action_button(look, key, "Unmute", Some(icon), true, false, on_toggle)
    } else if is_output {
        action_button(
            look,
            key,
            "Mute",
            Some(IconName::VolumeMute),
            false,
            false,
            on_toggle,
        )
    } else {
        icon_button(
            look,
            key,
            "Mute microphone",
            IconName::Mic,
            false,
            on_toggle,
        )
    };
    action_slot(btn)
}

pub(super) struct StreamRoleSpec {
    pub stream_id: u32,
    pub direction: AudioStreamDirection,
    pub muted: bool,
    pub accessible_label: String,
}

pub(super) fn stream_mute_slot(
    look: &KylverLook,
    spec: StreamRoleSpec,
    on_toggle: impl Fn(&mut SettingsState, &mut Tx) + 'static,
) -> El {
    let key = format!("audio-stream-{}-mute", spec.stream_id);
    if spec.muted {
        let icon = match spec.direction {
            AudioStreamDirection::Playback => IconName::Volume,
            AudioStreamDirection::Record => IconName::Mic,
        };
        let btn = action_button(look, key, "Unmute", Some(icon), true, false, on_toggle);
        return action_slot(btn);
    }

    let c = &look.kit.c;
    let (icon, label, ink) = match spec.direction {
        AudioStreamDirection::Playback => (IconName::Volume, "Playback", c.text_muted),
        AudioStreamDirection::Record => (IconName::Mic, "Recording", danger_ink(look)),
    };
    let btn = row()
        .key(key)
        .role("button")
        .label(spec.accessible_label)
        .min_h(28.0)
        .px(8.0)
        .py(4.0)
        .gap(6.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(Color::TRANSPARENT)
        .hover(c.hover)
        .press(c.pressed)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(on_toggle)
        .child(look.icon_el(icon, 14.0, ink))
        .child(
            text(label)
                .font(small_medium_font(look))
                .color(ink)
                .a11y_hidden(),
        );
    action_slot(btn)
}

pub(super) fn meter_readout(look: &KylverLook, label: String, color: Color) -> El {
    row()
        .key("audio-mic-meter-readout")
        .w(AUDIO_READOUT_WIDTH)
        .justify_end()
        .items_center()
        .child(
            text(label)
                .font(crate::controls::compact_font(look))
                .color(color),
        )
}

pub(super) fn plain_status_label(look: &KylverLook, label: &str, color: Color) -> El {
    text(label.to_owned())
        .font(small_medium_font(look))
        .color(color)
}
