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
pub(super) const AUDIO_CONTROL_GAP: f32 = 12.0;
pub(super) const AUDIO_SLOT_GAP: f32 = 14.0;
pub(super) const AUDIO_NARROW_BREAKPOINT: f32 = 460.0;
pub(super) const AUDIO_ROW_PAD_X: f32 = 18.0;
const AUDIO_ROW_GAP_X: f32 = 24.0;
const AUDIO_ROW_MIN_COPY_WIDE: f32 = 190.0;
const AUDIO_ROW_MIN_COPY_COMPACT: f32 = 160.0;

#[derive(Clone, Copy, Debug)]
pub(super) struct AudioLayout {
    pub compact: bool,
    pub slider_width: f32,
    pub picker_width: f32,
    pub align_meter_slot: bool,
    pub wrap_rows: bool,
}

impl AudioLayout {
    pub(super) fn for_viewport(compact: bool, content_width: f32) -> Self {
        let default_col_w = AUDIO_SLIDER_WIDTH + AUDIO_CONTROL_GAP + AUDIO_READOUT_WIDTH;
        let safe_w = if content_width.is_finite() {
            content_width.max(240.0)
        } else {
            default_col_w * 3.0
        };
        let align_meter_slot = safe_w >= AUDIO_NARROW_BREAKPOINT;
        let slider_width = if align_meter_slot {
            AUDIO_SLIDER_WIDTH
        } else {
            AUDIO_SLIDER_NARROW_WIDTH
        };
        let control_col_width = slider_width + AUDIO_CONTROL_GAP + AUDIO_READOUT_WIDTH;
        let inner_w = (safe_w - AUDIO_ROW_PAD_X * 2.0).max(0.0);
        let min_copy = if compact {
            AUDIO_ROW_MIN_COPY_COMPACT
        } else {
            AUDIO_ROW_MIN_COPY_WIDE
        };
        let unwrapped_needed = min_copy
            + AUDIO_ROW_GAP_X
            + AUDIO_ACTION_SLOT_WIDTH
            + AUDIO_SLOT_GAP
            + control_col_width;
        let wrap_rows = compact || !align_meter_slot || inner_w < unwrapped_needed;
        let picker_width = if compact {
            inner_w.clamp(160.0, control_col_width)
        } else {
            control_col_width
        };
        Self {
            compact,
            slider_width,
            picker_width,
            align_meter_slot,
            wrap_rows,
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
        .px(AUDIO_ROW_PAD_X)
        .py(15.0)
        .flex_wrap()
        .gaps(10.0, AUDIO_ROW_GAP_X)
        .items_center()
        .child(copy)
        .child(control)
}

pub(super) fn control_pair(layout: AudioLayout, first: El, second: El) -> El {
    if layout.align_meter_slot {
        row()
            .gap(AUDIO_SLOT_GAP)
            .flex_wrap()
            .max_w_full()
            .items_center()
            .child(first)
            .child(second)
    } else {
        col()
            .gap(10.0)
            .max_w_full()
            .items_start()
            .child(first)
            .child(second)
    }
}

pub(super) fn action_slot(control: El, layout: AudioLayout) -> El {
    let slot = row().items_center().child(control);
    if !layout.align_meter_slot {
        slot.justify_start()
    } else if layout.wrap_rows {
        slot.w(AUDIO_ACTION_SLOT_WIDTH).justify_start()
    } else {
        slot.w(AUDIO_ACTION_SLOT_WIDTH).justify_end()
    }
}

pub(super) fn action_slot_spacer() -> El {
    el().w(AUDIO_ACTION_SLOT_WIDTH).h(1.0).a11y_hidden()
}

pub(super) struct DeviceMuteSpec<'a> {
    pub device: &'a AudioDevice,
    pub is_output: bool,
    pub layout: AudioLayout,
}

pub(super) fn device_mute_slot(
    look: &KylverLook,
    spec: DeviceMuteSpec<'_>,
    on_toggle: impl Fn(&mut SettingsState, &mut Tx) + 'static,
) -> El {
    let key = if spec.is_output {
        format!("audio-output-mute-{}", spec.device.id)
    } else {
        format!("audio-input-mute-{}", spec.device.id)
    };
    let btn = if spec.device.muted {
        let icon = if spec.is_output {
            IconName::Volume
        } else {
            IconName::Mic
        };
        action_button(look, key, "Unmute", Some(icon), true, false, on_toggle)
    } else if spec.is_output {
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
    action_slot(btn, spec.layout)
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
    layout: AudioLayout,
    on_toggle: impl Fn(&mut SettingsState, &mut Tx) + 'static,
) -> El {
    let key = format!("audio-stream-{}-mute", spec.stream_id);
    if spec.muted {
        let icon = match spec.direction {
            AudioStreamDirection::Playback => IconName::Volume,
            AudioStreamDirection::Record => IconName::Mic,
        };
        let btn = action_button(look, key, "Unmute", Some(icon), true, false, on_toggle);
        return action_slot(btn, layout);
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
    action_slot(btn, layout)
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
