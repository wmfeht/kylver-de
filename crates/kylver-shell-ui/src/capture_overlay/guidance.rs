// SPDX-License-Identifier: MIT

use super::palette::OverlayPalette;
use super::{CaptureOverlayState, CaptureTargetKind};
use kylver_kit::icons::{IconName, icon_el};
use kylver_protocol::ipc::CaptureOverlayMode;
use rune::{El, TextStyle, col, row, text};

struct GuidanceCopy {
    icon: IconName,
    heading: &'static str,
    prefix: &'static str,
}

fn guidance_copy(state: &CaptureOverlayState) -> GuidanceCopy {
    let full_screen_prefix = if state.mode == CaptureOverlayMode::Video {
        "To record the full screen, press"
    } else {
        "To capture the full screen, press"
    };
    match (
        state.target_kind,
        state.region_too_small(),
        state.active_windows.is_empty(),
    ) {
        (CaptureTargetKind::Region, true, _) => GuidanceCopy {
            icon: IconName::SquareMousePointer,
            heading: "Select a larger region",
            prefix: "Select at least 8 × 8, or press",
        },
        (CaptureTargetKind::Region, false, _) => GuidanceCopy {
            icon: IconName::SquareMousePointer,
            heading: "Drag to select a region",
            prefix: full_screen_prefix,
        },
        (CaptureTargetKind::Window, _, true) => GuidanceCopy {
            icon: IconName::AppWindow,
            heading: "No windows on this workspace",
            prefix: full_screen_prefix,
        },
        (CaptureTargetKind::Window | CaptureTargetKind::FullScreen, _, _) => GuidanceCopy {
            icon: IconName::AppWindow,
            heading: "Select a window",
            prefix: "Hover and click a window, or press",
        },
    }
}

pub(super) fn render_keycap(pal: &OverlayPalette, scale: f32, label: &'static str) -> El {
    let min_h = (19.0 * scale).round();
    let pad_x = if label.len() == 1 { 5.0 } else { 6.0 };

    row()
        .min_w(min_h)
        .h(min_h)
        .px(pad_x)
        .items_center()
        .justify_center()
        .radius(pal.keycap_r)
        .fill(pal.keycap_bg)
        .border(1.0, pal.keycap_border)
        .a11y_hidden()
        .child(
            text(label)
                .font(TextStyle::new(11.0 * scale, 500.0))
                .color(pal.keycap_ink),
        )
}

pub(super) fn render_guidance_card(
    state: &CaptureOverlayState,
    pal: &OverlayPalette,
    scale: f32,
) -> El {
    let copy = guidance_copy(state);
    let hint_font = TextStyle::new(12.5 * scale, 400.0);

    let hint = row()
        .w_full()
        .flex_wrap()
        .items_center()
        .gap(5.0)
        .child(text(copy.prefix).font(hint_font).color(pal.body))
        .child(render_keycap(pal, scale, "3"))
        .child(text("then").font(hint_font).color(pal.body))
        .child(
            row()
                .items_center()
                .child(render_keycap(pal, scale, "Enter"))
                .child(text(".").font(hint_font).color(pal.body)),
        );

    row()
        .key("capture-guidance-card")
        .w_full()
        .px(24.0)
        .py(26.0)
        .gap(18.0)
        .items_center()
        .radius(pal.well_r)
        .fill(pal.well_bg)
        .child(icon_el(copy.icon, (28.0 * scale).round(), pal.accent_ink))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(6.0)
                .child(
                    text(copy.heading)
                        .font(TextStyle::new(15.0 * scale, 700.0))
                        .color(pal.heading)
                        .wrap(),
                )
                .child(hint),
        )
}

pub(super) fn render_fullscreen_banner(
    state: &CaptureOverlayState,
    pal: &OverlayPalette,
    scale: f32,
) -> El {
    let (vw, vh) = state.viewport;
    let verb = if state.mode == CaptureOverlayMode::Video {
        "record"
    } else {
        "capture"
    };
    let hint_font = TextStyle::new(12.5 * scale, 400.0);

    row()
        .key("capture-fullscreen-status")
        .w_full()
        .px(14.0)
        .py(10.0)
        .gap(10.0)
        .items_center()
        .flex_wrap()
        .radius(pal.well_r)
        .fill(pal.well_bg)
        .child(icon_el(
            IconName::Monitor,
            (16.0 * scale).round(),
            pal.accent_ink,
        ))
        .child(
            text(format!(
                "Full screen ({} × {})",
                vw.round() as u32,
                vh.round() as u32
            ))
            .font(TextStyle::new(12.5 * scale, 600.0))
            .color(pal.heading),
        )
        .child(
            row()
                .flex_wrap()
                .items_center()
                .gap(5.0)
                .child(
                    text("— click anywhere or press")
                        .font(hint_font)
                        .color(pal.body),
                )
                .child(render_keycap(pal, scale, "Enter"))
                .child(text(format!("to {verb}.")).font(hint_font).color(pal.body)),
        )
}
