// SPDX-License-Identifier: MIT

use kylver_kit::KylverLook;
use rune::{Color, El, col, el, row};

use crate::controls::{control_border, mix_srgb};

pub(super) const PREVIEW_WIDTH: f32 = 168.0;
const PREVIEW_HEIGHT: f32 = 98.0;
const GAP_SCALE: f32 = 0.60;
const MAX_SCALED_GAP: f32 = 16.0;
const MIN_VISIBLE_GAP: f32 = 1.5;

pub(super) struct LayoutPreviewSpec<'a> {
    pub(super) active_layout: &'a str,
    pub(super) layout_label: &'a str,
    pub(super) inner_gap: f32,
    pub(super) outer_gap: f32,
}

pub(super) fn layout_example(look: &KylverLook, spec: LayoutPreviewSpec<'_>) -> El {
    let outer_pad = scaled_gap(spec.outer_gap);
    let inner = scaled_gap(spec.inner_gap);
    let slug = spec
        .active_layout
        .strip_prefix("kylver.")
        .unwrap_or(spec.active_layout);

    let body = match slug {
        "master" => master_panes(look, inner),
        "dwindle" => dwindle_panes(look, inner),
        "scroll" => scroll_panes(look, inner),
        "floating" => floating_panes(look),
        _ => generic_panes(look, inner),
    };

    let a11y_label = format!(
        "{} layout example with {:.0} px inner gap and {:.0} px outer gap",
        spec.layout_label,
        clean_gap(spec.inner_gap),
        clean_gap(spec.outer_gap),
    );

    el().key("windows-layout-preview")
        .role("img")
        .label(a11y_label)
        .w(PREVIEW_WIDTH)
        .h(PREVIEW_HEIGHT)
        .px(outer_pad)
        .py(outer_pad)
        .radius(look.round(6.0))
        .fill(preview_well_fill(look))
        .border(1.0, control_border(look))
        .child(body.a11y_hidden())
}

fn preview_well_fill(look: &KylverLook) -> Color {
    let bar = look.transparency.opaque(look.bg_bar);
    if look.is_light {
        mix_srgb(bar, look.border_base, 0.35)
    } else {
        mix_srgb(bar, Color::BLACK, 0.18)
    }
}

fn clean_gap(gap_px: f32) -> f32 {
    if gap_px.is_finite() {
        gap_px.max(0.0)
    } else {
        0.0
    }
}

fn scaled_gap(gap_px: f32) -> f32 {
    let clean = clean_gap(gap_px);
    if clean <= 0.0 {
        0.0
    } else {
        (clean * GAP_SCALE).clamp(MIN_VISIBLE_GAP, MAX_SCALED_GAP)
    }
}

fn primary_pane(look: &KylverLook) -> El {
    let kit = &look.kit;
    el().radius(look.round(3.0))
        .fill(kit.alpha(kit.c.bg_accent, 0.26))
        .border(1.0, kit.alpha(kit.c.bg_accent, 0.72))
}

fn secondary_pane(look: &KylverLook) -> El {
    let kit = &look.kit;
    el().radius(look.round(3.0))
        .fill(kit.alpha(kit.c.surface_raised, 0.95))
        .border(1.0, control_border(look))
}

fn peek_pane(look: &KylverLook) -> El {
    let kit = &look.kit;
    el().radius(look.round(3.0))
        .fill(kit.alpha(kit.c.surface_raised, 0.55))
        .border(1.0, kit.alpha(control_border(look), 0.70))
}

fn master_panes(look: &KylverLook, inner: f32) -> El {
    let stack = col()
        .grow(1.0)
        .h_full()
        .gap(inner)
        .child(secondary_pane(look).w_full().grow(1.0))
        .child(secondary_pane(look).w_full().grow(1.0));
    row()
        .w_full()
        .h_full()
        .gap(inner)
        .child(primary_pane(look).h_full().grow(1.45))
        .child(stack)
}

fn dwindle_panes(look: &KylverLook, inner: f32) -> El {
    let bottom = row()
        .w_full()
        .grow(1.0)
        .gap(inner)
        .child(secondary_pane(look).h_full().grow(1.0))
        .child(secondary_pane(look).h_full().grow(1.0));
    let right = col()
        .grow(1.0)
        .h_full()
        .gap(inner)
        .child(secondary_pane(look).w_full().grow(1.0))
        .child(bottom);
    row()
        .w_full()
        .h_full()
        .gap(inner)
        .child(primary_pane(look).h_full().grow(1.0))
        .child(right)
}

fn scroll_panes(look: &KylverLook, inner: f32) -> El {
    row()
        .w_full()
        .h_full()
        .gap(inner)
        .child(peek_pane(look).w(16.0).h_full())
        .child(primary_pane(look).h_full().grow(1.0))
        .child(secondary_pane(look).h_full().grow(1.0))
        .child(peek_pane(look).w(16.0).h_full())
}

fn floating_panes(look: &KylverLook) -> El {
    el().w_full()
        .h_full()
        .child(secondary_pane(look).pin(Some(0.0), Some(0.0), Some(38.0), Some(20.0)))
        .child(primary_pane(look).pin(Some(32.0), Some(16.0), Some(0.0), Some(0.0)))
}

fn generic_panes(look: &KylverLook, inner: f32) -> El {
    row()
        .w_full()
        .h_full()
        .gap(inner)
        .child(primary_pane(look).h_full().grow(1.0))
        .child(secondary_pane(look).h_full().grow(1.0))
}
