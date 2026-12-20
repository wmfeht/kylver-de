// SPDX-License-Identifier: MIT

//! Reusable visual primitives for [`super::HdrPopoverSurface`]: header, summary card, tabs,
//! inline 15s revert banner, override dots, sliders, segmented rows, preset pills, and footer.

use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{
    PanelSliderSpec, PanelStyle, SegmentOption, panel_slider_styled, resolve_panel_radius,
    resolve_pill_radius, scale_text_style, segmented_control_styled, toggle_switch_styled,
};
use kylver_tokens::hdr::{HdrPreset, HdrRuleSource, builtin_hdr_presets};
use rune::{Cursor, El, Tx, col, el, row, spacer, text};

use super::footer::small_action_btn;
use super::state::{HdrControlRow, HdrDockSide, HdrPopoverState, HdrPopoverTab};

pub(super) const INNER_SLIDER_WIDTH: f32 = 328.0;

pub(super) struct SliderRowSpec<'a> {
    pub(super) key: &'a str,
    pub(super) label: &'a str,
    pub(super) value_label: &'a str,
    pub(super) row_id: HdrControlRow,
    pub(super) value: f64,
    pub(super) min: f64,
    pub(super) max: f64,
    pub(super) step: Option<f64>,
}

pub(super) fn header_bar(state: &HdrPopoverState, look: &KylverLook, style: PanelStyle) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let title_font = scale_text_style(kit.ty.ui_medium, style.font_scale);
    let dock_icon = match state.dock_side {
        HdrDockSide::Right => IconName::ArrowLeft,
        HdrDockSide::Left => IconName::ArrowRight,
    };
    let ab_active = state.snapshot.ab_bypass;
    let ab_btn = ab_button(
        ab_active,
        look,
        style,
        state.snapshot.target_window_id.is_some(),
    );

    row()
        .key("hdr-popover-header")
        .w_full()
        .gap(6.0)
        .items_center()
        .child(icon_el(IconName::Sun, 15.0, c.bg_accent))
        .child(text("HDR Controls").font(title_font).color(c.text_strong))
        .child(spacer())
        .child(icon_btn(
            "hdr-btn-dock",
            "Flip popover dock side",
            dock_icon,
            look,
            style,
            HdrPopoverState::toggle_dock_side,
        ))
        .child(ab_btn)
        .child(icon_btn(
            "hdr-btn-settings",
            "Open Display Settings",
            IconName::Settings,
            look,
            style,
            HdrPopoverState::open_display_settings,
        ))
        .child(icon_btn(
            "hdr-btn-close",
            "Close HDR Controls",
            IconName::Close,
            look,
            style,
            HdrPopoverState::request_close,
        ))
}

fn ab_button(active: bool, look: &KylverLook, style: PanelStyle, enabled: bool) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let r = resolve_panel_radius(look.round(6.0), style.corner_radius);
    let fill = if active {
        kit.alpha(c.bg_accent, 0.24)
    } else {
        look.fill.muted
    };
    let ink = if !enabled {
        c.text_muted
    } else if active {
        c.text_accent
    } else {
        c.text_base
    };
    let btn = row()
        .key("hdr-btn-ab")
        .role("button")
        .label("Toggle A/B compare")
        .h(24.0)
        .px(7.0)
        .gap(4.0)
        .items_center()
        .radius(r)
        .fill(fill)
        .border(
            1.0,
            if active {
                kit.alpha(c.bg_accent, 0.65)
            } else {
                kit.alpha(c.std_border, c.std_border.a * 0.55)
            },
        )
        .child(el().size(6.0, 6.0).radius(3.0).fill(if active {
            c.bg_accent
        } else {
            c.text_muted
        }))
        .child(
            text("A/B")
                .font(scale_text_style(kit.ty.small_medium, style.font_scale))
                .color(ink),
        );
    if !enabled {
        btn.disabled(true)
    } else {
        btn.hover_fill(c.hover)
            .press_fill(c.pressed)
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut HdrPopoverState| {
                let next = !s.snapshot.ab_bypass;
                let _ = s.set_ab_bypass(next);
            })
    }
}

fn icon_btn(
    key: &'static str,
    label: &'static str,
    icon: IconName,
    look: &KylverLook,
    style: PanelStyle,
    on_press: fn(&mut HdrPopoverState),
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    el().key(key)
        .role("button")
        .label(label)
        .size(24.0, 24.0)
        .center()
        .radius(resolve_panel_radius(look.round(6.0), style.corner_radius))
        .hover_fill(c.hover)
        .press_fill(c.pressed)
        .cursor(Cursor::Pointer)
        .on_press(on_press)
        .child(icon_el(icon, 13.0, c.text_base))
}

pub(super) fn target_summary_card(
    state: &HdrPopoverState,
    look: &KylverLook,
    style: PanelStyle,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let snap = &state.snapshot;
    let title = if snap.target_window_id.is_some() {
        if snap.target_window_title.trim().is_empty() {
            snap.target_app_id.as_str()
        } else {
            snap.target_window_title.as_str()
        }
    } else if state.window_closed_notice {
        "Target window closed"
    } else {
        "No focused window"
    };
    let format_pill_text = if snap.target_window_id.is_none() {
        "OUTPUT".to_owned()
    } else if snap.target_content_is_hdr {
        let tf = if snap.target_content_transfer.is_empty() {
            "PQ"
        } else {
            snap.target_content_transfer.as_str()
        };
        match snap.target_content_max_nits {
            Some(nits) => format!("HDR · {tf} {nits}"),
            None => format!("HDR · {tf}"),
        }
    } else {
        let tf = if snap.target_content_transfer.is_empty() {
            "sRGB"
        } else {
            snap.target_content_transfer.as_str()
        };
        format!("SDR · {tf}")
    };
    let out_label = if snap.output_name.is_empty() {
        "Display"
    } else {
        snap.output_name.as_str()
    };
    let mode_label = if snap.output_hdr_enabled {
        "HDR ON"
    } else {
        "HDR OFF"
    };
    let subtitle = format!(
        "{out_label} · {mode_label} · {} nit peak",
        snap.output_effective_peak_nits
    );
    let source_badge = match snap.resolved_window.source {
        HdrRuleSource::OutputDefault => "Default",
        HdrRuleSource::SessionOverride => "Unsaved •",
        HdrRuleSource::SavedRule => match snap.resolved_window.matched_rule_id.as_deref() {
            Some(id) if id.starts_with("app:") => "Saved for App •",
            Some(id) if id.starts_with("window:") => "Saved for Window •",
            _ => "Saved Rule •",
        },
    };

    let mut card = col()
        .key("hdr-target-summary")
        .w_full()
        .padding(10.0)
        .gap(4.0)
        .radius(resolve_panel_radius(look.round(8.0), style.corner_radius))
        .fill(look.fill.muted)
        .border(1.0, kit.alpha(c.std_border, c.std_border.a * 0.5))
        .child(
            row()
                .w_full()
                .gap(6.0)
                .items_center()
                .child(icon_el(IconName::AppWindow, 13.0, c.text_muted))
                .child(
                    text(title)
                        .font(scale_text_style(kit.ty.ui_medium, style.font_scale))
                        .color(c.text_strong)
                        .truncate(),
                )
                .child(spacer())
                .child(status_pill(
                    "hdr-format-pill",
                    &format_pill_text,
                    snap.target_content_is_hdr,
                    look,
                    style,
                )),
        )
        .child(
            row()
                .w_full()
                .gap(6.0)
                .items_center()
                .child(
                    text(subtitle)
                        .font(scale_text_style(kit.ty.small, style.font_scale))
                        .color(c.text_muted)
                        .truncate(),
                )
                .child(spacer())
                .child(
                    text(source_badge)
                        .font(scale_text_style(kit.ty.small_medium, style.font_scale))
                        .color(
                            if snap.resolved_window.source == HdrRuleSource::OutputDefault {
                                c.text_muted
                            } else {
                                c.text_accent
                            },
                        ),
                ),
        );

    if let Some(parent) = &snap.inherited_from_window_title {
        card = card.child(
            row()
                .key("hdr-inherit-badge")
                .w_full()
                .pt(2.0)
                .gap(4.0)
                .items_center()
                .child(
                    text(format!("Inheriting from {parent}"))
                        .font(scale_text_style(kit.ty.small_medium, style.font_scale))
                        .color(c.text_accent)
                        .truncate(),
                ),
        );
    }
    card
}

pub(super) fn status_pill(
    key: &'static str,
    label: &str,
    accent: bool,
    look: &KylverLook,
    style: PanelStyle,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    el().key(key)
        .px(6.0)
        .py(2.0)
        .radius(resolve_pill_radius(10.0, style.corner_radius))
        .fill(if accent {
            kit.alpha(c.bg_accent, 0.20)
        } else {
            kit.alpha(c.surface_raised, 0.7)
        })
        .child(
            text(label)
                .font(scale_text_style(kit.ty.small_medium, style.font_scale))
                .color(if accent { c.text_accent } else { c.text_base }),
        )
}

pub(super) fn revert_banner(
    state: &HdrPopoverState,
    look: &KylverLook,
    style: PanelStyle,
) -> Option<El> {
    let pending = state.snapshot.revert_pending.as_ref()?;
    let kit = &look.kit;
    let c = &kit.c;
    let msg = if pending.remaining_secs > 0 {
        if pending.output_name.is_empty() {
            format!("Keep HDR? Reverting in {}s", pending.remaining_secs)
        } else {
            format!(
                "Keep HDR on {}? Reverting in {}s",
                pending.output_name, pending.remaining_secs
            )
        }
    } else if let Some(err) = &pending.error_message {
        err.clone()
    } else {
        return None;
    };
    let mut banner = col()
        .key("hdr-revert-banner")
        .w_full()
        .padding(9.0)
        .gap(6.0)
        .radius(resolve_panel_radius(look.round(8.0), style.corner_radius))
        .fill(kit.alpha(look.text_warning, 0.14))
        .border(1.0, kit.alpha(look.text_warning, 0.55))
        .child(
            row()
                .w_full()
                .gap(6.0)
                .items_center()
                .child(icon_el(IconName::Warning, 13.0, look.text_warning))
                .child(
                    text(msg)
                        .font(scale_text_style(kit.ty.small_medium, style.font_scale))
                        .color(c.text_strong),
                ),
        );
    if pending.remaining_secs > 0 {
        banner = banner.child(
            row()
                .w_full()
                .gap(6.0)
                .child(small_action_btn(
                    "hdr-btn-keep",
                    "Keep",
                    true,
                    true,
                    look,
                    style,
                    |s| s.confirm_revert(true),
                ))
                .child(small_action_btn(
                    "hdr-btn-revert",
                    "Revert",
                    false,
                    true,
                    look,
                    style,
                    |s| s.confirm_revert(false),
                )),
        );
    }
    Some(banner)
}

pub(super) fn tab_bar(state: &HdrPopoverState, look: &KylverLook, style: PanelStyle) -> El {
    let out_name = if state.snapshot.output_name.is_empty() {
        "Display Output".to_owned()
    } else {
        format!("Display Output ({})", state.snapshot.output_name)
    };
    let win_disabled = state.snapshot.target_window_id.is_none();
    let opts = [
        SegmentOption {
            id: "window",
            label: "This Window",
            disabled: win_disabled,
        },
        SegmentOption {
            id: "output",
            label: &out_name,
            disabled: false,
        },
    ];
    let selected = usize::from(state.active_tab == HdrPopoverTab::Output);
    segmented_control_styled(
        "hdr-tab-bar",
        &opts,
        selected,
        look,
        style,
        |s: &mut HdrPopoverState, idx| {
            s.set_tab(if idx == 0 {
                HdrPopoverTab::Window
            } else {
                HdrPopoverTab::Output
            });
        },
    )
}

pub(super) fn preset_strip(state: &HdrPopoverState, look: &KylverLook, style: PanelStyle) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let presets: Vec<HdrPreset> = if state.snapshot.presets.is_empty() {
        builtin_hdr_presets()
    } else {
        state.snapshot.presets.clone()
    };
    let mut strip = row().key("hdr-presets").w_full().gap(4.0).items_center();
    for preset in presets {
        let label = preset.label.clone();
        let key = format!("hdr-preset-{}", preset.slug);
        let p = preset.clone();
        let pill = el()
            .key(key)
            .role("button")
            .label(format!("Apply {label} preset"))
            .grow(1.0)
            .min_w(0.0)
            .h(24.0)
            .px(5.0)
            .center()
            .radius(resolve_pill_radius(6.0, style.corner_radius))
            .fill(look.fill.muted)
            .border(1.0, kit.alpha(c.std_border, c.std_border.a * 0.45))
            .hover_fill(c.hover)
            .press_fill(c.pressed)
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut HdrPopoverState| s.apply_preset(&p))
            .child(
                text(label)
                    .font(scale_text_style(kit.ty.small_medium, style.font_scale))
                    .color(c.text_base)
                    .truncate(),
            );
        strip = strip.child(pill);
    }
    strip
}

pub(super) fn slider_row(
    state: &HdrPopoverState,
    spec: SliderRowSpec<'_>,
    look: &KylverLook,
    style: PanelStyle,
    on_change: impl Fn(&mut HdrPopoverState, f32, &mut Tx) + 'static,
) -> El {
    let overridden = state.is_row_overridden(spec.row_id);
    let focused = state.focused_row == Some(spec.row_id);
    let row_id = spec.row_id;
    let slider = panel_slider_styled(
        PanelSliderSpec {
            key: spec.key,
            label: "",
            a11y_label: spec.label,
            value_label: None,
            value: spec.value,
            min: spec.min,
            max: spec.max,
            step: spec.step,
            ticks: &[],
            track_width: INNER_SLIDER_WIDTH,
        },
        look,
        style,
        on_change,
    );
    wrap_control_row(
        ControlRowMeta {
            key: spec.key,
            label: spec.label,
            value_label: Some(spec.value_label),
            row_id,
            overridden,
            focused,
        },
        slider,
        look,
        style,
    )
}

pub(super) struct SegmentRowSpec<'a> {
    pub(super) key: &'a str,
    pub(super) label: &'a str,
    pub(super) row_id: HdrControlRow,
    pub(super) options: &'a [SegmentOption<'a>],
    pub(super) selected: usize,
}

pub(super) fn segment_row(
    state: &HdrPopoverState,
    spec: SegmentRowSpec<'_>,
    look: &KylverLook,
    style: PanelStyle,
    on_select: impl Fn(&mut HdrPopoverState, usize) + Clone + 'static,
) -> El {
    let overridden = state.is_row_overridden(spec.row_id);
    let focused = state.focused_row == Some(spec.row_id);
    let seg = segmented_control_styled(
        spec.key,
        spec.options,
        spec.selected,
        look,
        style,
        on_select,
    );
    wrap_control_row(
        ControlRowMeta {
            key: spec.key,
            label: spec.label,
            value_label: None,
            row_id: spec.row_id,
            overridden,
            focused,
        },
        seg,
        look,
        style,
    )
}

struct ControlRowMeta<'a> {
    key: &'a str,
    label: &'a str,
    value_label: Option<&'a str>,
    row_id: HdrControlRow,
    overridden: bool,
    focused: bool,
}

fn wrap_control_row(
    meta: ControlRowMeta<'_>,
    body: El,
    look: &KylverLook,
    style: PanelStyle,
) -> El {
    let ControlRowMeta {
        key,
        label,
        value_label,
        row_id,
        overridden,
        focused,
    } = meta;
    let kit = &look.kit;
    let c = &kit.c;
    let mut header = row().w_full().gap(5.0).items_center().child(
        text(label)
            .font(scale_text_style(kit.ty.small_medium, style.font_scale))
            .color(if focused { c.text_strong } else { c.text_base })
            .truncate(),
    );
    if overridden {
        header = header.child(override_dot(key, row_id, look));
    }
    header = header.child(spacer());
    if let Some(val) = value_label {
        header = header.child(
            text(val)
                .font(scale_text_style(kit.ty.small, style.font_scale))
                .color(c.text_muted),
        );
    }

    let mut container = col()
        .key(format!("{key}-row"))
        .w_full()
        .px(4.0)
        .py(2.0)
        .gap(2.0)
        .radius(resolve_panel_radius(look.round(6.0), style.corner_radius))
        .on_secondary_press(
            move |s: &mut HdrPopoverState, _press: rune::PointerPress, _tx: &mut Tx| {
                let _ = s.clear_row(row_id);
            },
        )
        .child(header)
        .child(body);
    if focused {
        container = container
            .fill(kit.alpha(c.bg_accent, 0.08))
            .border(1.0, kit.alpha(c.bg_accent, 0.45));
    }
    container
}

fn override_dot(key: &str, row_id: HdrControlRow, look: &KylverLook) -> El {
    let c = &look.kit.c;
    el().key(format!("{key}-override-dot"))
        .role("button")
        .label("Reset field to inherited value")
        .size(14.0, 14.0)
        .center()
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut HdrPopoverState| {
            let _ = s.clear_row(row_id);
        })
        .on_secondary_press(
            move |s: &mut HdrPopoverState, _press: rune::PointerPress, _tx: &mut Tx| {
                let _ = s.clear_row(row_id);
            },
        )
        .child(el().size(6.0, 6.0).radius(3.0).fill(c.bg_accent))
}

pub(super) struct ToggleRowSpec<'a> {
    pub(super) key: &'a str,
    pub(super) label: &'a str,
    pub(super) row_id: HdrControlRow,
    pub(super) checked: bool,
    pub(super) disabled: bool,
}

pub(super) fn focusable_toggle_row(
    state: &HdrPopoverState,
    spec: ToggleRowSpec<'_>,
    look: &KylverLook,
    style: PanelStyle,
    on_toggle: impl Fn(&mut HdrPopoverState) + 'static,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let focused = state.focused_row == Some(spec.row_id);
    let inner = if spec.disabled {
        let track_w = 34.0;
        let track_h = 18.0;
        let knob_d = 12.0;
        let knob_x = if spec.checked {
            track_w - knob_d - 3.0
        } else {
            3.0
        };
        row()
            .key(spec.key)
            .role("switch")
            .label(spec.label)
            .checked(spec.checked)
            .disabled(true)
            .w_full()
            .h(30.0)
            .px(8.0)
            .gap(10.0)
            .items_center()
            .radius(resolve_panel_radius(look.round(6.0), style.corner_radius))
            .child(
                text(spec.label)
                    .font(scale_text_style(kit.ty.ui_compact, style.font_scale))
                    .color(c.text_muted)
                    .truncate(),
            )
            .child(spacer())
            .child(
                el().size(track_w, track_h)
                    .radius(resolve_pill_radius(track_h * 0.5, style.corner_radius))
                    .fill(kit.alpha(look.fill.muted, 0.5))
                    .border(1.0, kit.alpha(c.std_border, c.std_border.a * 0.45))
                    .child(
                        el().absolute(knob_x, (track_h - knob_d) * 0.5)
                            .size(knob_d, knob_d)
                            .radius(resolve_pill_radius(knob_d * 0.5, style.corner_radius))
                            .fill(kit.alpha(c.text_muted, 0.5)),
                    ),
            )
    } else {
        toggle_switch_styled(spec.key, spec.label, spec.checked, look, style, on_toggle)
    };
    let mut wrap = col()
        .key(format!("{}-row", spec.key))
        .w_full()
        .radius(resolve_panel_radius(look.round(6.0), style.corner_radius))
        .child(inner);
    if focused {
        wrap = wrap
            .fill(kit.alpha(c.bg_accent, 0.08))
            .border(1.0, kit.alpha(c.bg_accent, 0.45));
    }
    wrap
}
