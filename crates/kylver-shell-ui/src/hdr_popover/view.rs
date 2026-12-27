// SPDX-License-Identifier: MIT

use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{
    PanelStyle, panel_card_frame_with_effects, resolve_panel_radius, scale_text_style,
};
use rune::{Color, Cx, El, ScrollSpec, Tx, col, el, row, text};

use super::controls::{header_bar, preset_strip, revert_banner, tab_bar, target_summary_card};
use super::footer::{footer_bar, section_divider, small_action_btn, transparent_backdrop};
use super::hdr_view::native_hdr_controls;
use super::output_view::output_tab;
use super::sdr_view::sdr_to_hdr_controls;
use super::state::{
    HDR_BODY_SCROLL_KEY, HDR_POPOVER_MARGIN_PX, HDR_POPOVER_TOP_OFFSET_PX, HdrPopoverState,
    HdrPopoverTab,
};

pub(super) fn lerp(norm: f32, min: f32, max: f32) -> f32 {
    (min + norm.clamp(0.0, 1.0) * (max - min)).clamp(min, max)
}

fn scroll_body(content: El, body_max_h: f32) -> El {
    col()
        .key(HDR_BODY_SCROLL_KEY)
        .w_full()
        .max_h(body_max_h)
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(content)
}

fn estimate_pinned_height(state: &HdrPopoverState, has_footer: bool, font_scale: f32) -> f32 {
    let scale = font_scale.max(1.0);
    let mut pinned = 28.0 + 34.0 + 68.0 + 42.0;
    if state.snapshot.inherited_from_window_title.is_some() {
        pinned += 22.0 * scale;
    }
    if state.snapshot.revert_pending.is_some() {
        pinned += 76.0 * scale;
    }
    if has_footer {
        pinned += 21.0 + 28.0 * scale + 6.0;
        if state.save_menu_open {
            pinned += 20.0 + 124.0 * scale;
            let all_enabled =
                state.enabled_save_scopes().len() == super::state::HdrSaveScope::ALL.len();
            if !all_enabled {
                pinned += 30.0 * scale;
            }
        }
        if matches!(
            state
                .snapshot
                .target_app_id
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "wine" | "steam" | "electron"
        ) {
            pinned += 22.0 * scale;
        }
    }
    pinned
}

fn popover_body(
    state: &HdrPopoverState,
    look: &KylverLook,
    style: PanelStyle,
    body_max_h: f32,
) -> Vec<El> {
    match state.active_tab {
        HdrPopoverTab::Output => {
            vec![scroll_body(output_tab(state, look, style), body_max_h)]
        }
        HdrPopoverTab::Window
            if !state.snapshot.target_content_is_hdr && !state.snapshot.output_hdr_enabled =>
        {
            vec![scroll_body(
                sdr_on_hdr_off_card(state, look, style),
                body_max_h,
            )]
        }
        HdrPopoverTab::Window => {
            let mut body = col().w_full().gap(8.0);
            if state.snapshot.target_content_is_hdr && !state.snapshot.output_hdr_enabled {
                body = body.child(hdr_window_on_sdr_banner(state, look, style));
            }
            body = body
                .child(preset_strip(state, look, style))
                .child(section_divider(look));
            if state.snapshot.target_content_is_hdr {
                body = body.child(native_hdr_controls(state, look, style));
            } else {
                body = body.child(sdr_to_hdr_controls(state, look, style));
            }
            vec![
                scroll_body(body, body_max_h),
                section_divider(look),
                footer_bar(state, look, style),
            ]
        }
    }
}

pub(super) fn render_popover(state: &HdrPopoverState, _cx: &mut Cx<HdrPopoverState>) -> El {
    let look = &state.look;
    let style = PanelStyle::from_look(look);
    let corner_radius = state.card_corner_radius();
    let card_bounds = state.card_rect();
    let max_h = (state.viewport.1 - HDR_POPOVER_TOP_OFFSET_PX - HDR_POPOVER_MARGIN_PX).max(160.0);
    let has_footer = state.active_tab == HdrPopoverTab::Window
        && (state.snapshot.target_content_is_hdr || state.snapshot.output_hdr_enabled);
    let body_max_h =
        (max_h - estimate_pinned_height(state, has_footer, style.font_scale)).max(120.0);

    let mut children = vec![
        header_bar(state, look, style),
        target_summary_card(state, look, style),
    ];
    if let Some(banner) = revert_banner(state, look, style) {
        children.push(banner);
    }
    children.push(tab_bar(state, look, style));
    children.extend(popover_body(state, look, style, body_max_h));

    let card = panel_card_frame_with_effects(
        "hdr-popover-card",
        "HDR Controls",
        card_bounds.width,
        corner_radius,
        1.0,
        look,
        None,
        children,
    )
    .motion(rune::Spring::NONE)
    .max_h(max_h)
    .on_layout(|s: &mut HdrPopoverState, rect: [f32; 4]| {
        s.measured_card_rect = Some(rect);
    })
    .on_background_press(|_s: &mut HdrPopoverState, tx: &mut Tx| {
        tx.live_only();
    })
    .preserve_focus_on_press(true);

    let card_slot = col()
        .key("hdr-popover-card-slot")
        .motion(rune::Spring::NONE)
        .absolute(card_bounds.x, HDR_POPOVER_TOP_OFFSET_PX)
        .max_h(max_h)
        .child(card);

    el().key("hdr-popover-stage")
        .motion(rune::Spring::NONE)
        .w_full()
        .h_full()
        .fill(Color::TRANSPARENT)
        .child(transparent_backdrop())
        .child(card_slot)
}

fn sdr_on_hdr_off_card(state: &HdrPopoverState, look: &KylverLook, style: PanelStyle) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let out_name = if state.snapshot.output_name.is_empty() {
        "this display"
    } else {
        state.snapshot.output_name.as_str()
    };
    let capable =
        state.snapshot.output_hdr_capable || state.snapshot.output_config.force_hdr_capable;
    let mut actions = row().w_full().gap(6.0);
    if capable {
        let label = format!("Turn HDR On ({out_name})");
        actions = actions.child(small_action_btn(
            "hdr-btn-turn-on",
            &label,
            true,
            true,
            look,
            style,
            |s| s.toggle_output_hdr(true),
        ));
    }
    actions = actions.child(small_action_btn(
        "hdr-btn-open-display-settings",
        "Open Display Settings",
        false,
        true,
        look,
        style,
        HdrPopoverState::open_display_settings,
    ));

    col()
        .key("hdr-off-compact-card")
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .radius(resolve_panel_radius(look.round(8.0), style.corner_radius))
        .fill(look.fill.muted)
        .border(1.0, kit.alpha(c.std_border, c.std_border.a * 0.5))
        .child(
            text(format!("HDR is off on {out_name}"))
                .font(scale_text_style(kit.ty.ui_medium, style.font_scale))
                .color(c.text_strong),
        )
        .child(
            text("Enable HDR to unlock SDR brightness, OLED gamma, and AutoHDR controls.")
                .font(scale_text_style(kit.ty.small, style.font_scale))
                .color(c.text_muted),
        )
        .child(actions)
}

fn hdr_window_on_sdr_banner(state: &HdrPopoverState, look: &KylverLook, style: PanelStyle) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let out_name = if state.snapshot.output_name.is_empty() {
        "Display"
    } else {
        state.snapshot.output_name.as_str()
    };
    let capable =
        state.snapshot.output_hdr_capable || state.snapshot.output_config.force_hdr_capable;
    let mut bar = row()
        .key("hdr-on-sdr-banner")
        .w_full()
        .padding(8.0)
        .gap(6.0)
        .items_center()
        .radius(resolve_panel_radius(look.round(8.0), style.corner_radius))
        .fill(kit.alpha(c.bg_accent, 0.12))
        .border(1.0, kit.alpha(c.bg_accent, 0.45))
        .child(icon_el(IconName::Warning, 13.0, c.text_accent))
        .child(
            text(format!(
                "{out_name} is in SDR mode — tone-mapping HDR to SDR"
            ))
            .font(scale_text_style(kit.ty.small, style.font_scale))
            .color(c.text_strong)
            .grow(1.0)
            .min_w(0.0)
            .truncate(),
        );
    if capable {
        bar = bar.child(small_action_btn(
            "hdr-btn-turn-on-inline",
            "Turn HDR On",
            true,
            true,
            look,
            style,
            |s| s.toggle_output_hdr(true),
        ));
    }
    bar
}
