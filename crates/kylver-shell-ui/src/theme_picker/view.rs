// SPDX-License-Identifier: MIT

use std::sync::{Arc, Mutex};

use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_services::ThemeCatalogEntry;
use kylver_shell_core::{ComponentHost, ShellAction};
use rune::{Color, El, col, el, row, text};

use super::card::{ThemeCardCtx, render_theme_card};
use super::state::{ConfirmChoice, ThemePickerAction, ThemePickerState};
use crate::luau_renderer::ScaledImagePool;
use crate::picker_common::{
    CardTransform, DOT_GAP, DOT_MARK_SIZE, DOT_TARGET_SIZE, DiffuseBackdropSpec, DotWindowSpec,
    FontSpec, RAIL_PAD_H, apply_panel_surface_effects, bg_deep, body_font, dot_window, positive_or,
    reflow_motion, render_diffuse_backdrop, resolve_radius, wheel_direction,
};

const VISIBLE_RADIUS: usize = 4;
const ACTIVE_DOT_SIZE: f32 = 10.0;

#[derive(Clone, Copy, Debug)]
struct Metrics {
    hero_w: f32,
    hero_h: f32,
    panel_w: f32,
    stage_w: f32,
    stage_h: f32,
    inner_w: f32,
    inset: f32,
    pad_h: f32,
    pad_top: f32,
    pad_bottom: f32,
    layout_gap: f32,
    filter_h: f32,
    rail_h: f32,
    footer_h: f32,
    show_footer: bool,
    font_scale: f32,
    nav_btn_w: f32,
    nav_btn_h: f32,
    nav_gap: f32,
    nav_icon_size: f32,
}

struct ChromeSpacing {
    pad_h: f32,
    pad_top: f32,
    pad_bottom: f32,
    layout_gap: f32,
    nav_btn_w: f32,
    nav_btn_h: f32,
    nav_gap: f32,
    nav_icon_size: f32,
}

fn chrome_spacing(compact: bool, narrow: bool) -> ChromeSpacing {
    let (pad_h, nav_btn_w, nav_btn_h, nav_gap, nav_icon_size) = if narrow {
        (10.0, 28.0, 44.0, 6.0, 16.0)
    } else {
        (20.0, 48.0, 64.0, 12.0, 20.0)
    };
    let (pad_top, pad_bottom, layout_gap) = if compact {
        (8.0, 8.0, 6.0)
    } else {
        (18.0, 16.0, 14.0)
    };
    ChromeSpacing {
        pad_h,
        pad_top,
        pad_bottom,
        layout_gap,
        nav_btn_w,
        nav_btn_h,
        nav_gap,
        nav_icon_size,
    }
}

fn compute_metrics(output_size: (f32, f32), font_scale: f32, has_filter: bool) -> Metrics {
    let mon_w = positive_or(output_size.0, 1920.0);
    let mon_h = positive_or(output_size.1, 1080.0);
    let font_scale = font_scale.max(1.0);
    let compact = mon_h < 460.0;
    let show_footer = !(compact && font_scale > 1.8);
    let sp = chrome_spacing(compact, mon_w < 680.0);
    let side_chrome = sp.pad_h + sp.nav_btn_w + sp.nav_gap;
    let filter_h = if has_filter {
        32.0_f32.max((22.0 * font_scale).ceil() + 8.0)
    } else {
        0.0
    };
    let rail_h = DOT_TARGET_SIZE.max((16.0 * font_scale).ceil());
    let (footer_h, sep_h, base_gaps) = if show_footer {
        (32.0_f32.max((26.0 * font_scale).ceil() + 6.0), 1.0, 3.0)
    } else {
        (0.0, 0.0, 1.0)
    };
    let gap_count = base_gaps + if has_filter { 1.0 } else { 0.0 };
    let chrome_h = sp.pad_top
        + sp.pad_bottom
        + filter_h
        + rail_h
        + sep_h
        + footer_h
        + gap_count * sp.layout_gap;
    let stage_limit = (mon_h * 0.85).floor() - chrome_h;
    let stage_w_max = ((mon_w * 0.94).floor() - 2.0 * side_chrome).max(1.0);
    let hero_w = ((mon_w * 0.34).floor().clamp(400.0, 580.0)).min((stage_w_max * 0.85).floor());
    let natural_h = (hero_w * 0.68).floor();
    let inset = ((stage_limit - natural_h) * 0.5).floor().clamp(10.0, 20.0);
    let hero_h = natural_h.min(stage_limit - 2.0 * inset).max(1.0);
    let stage_w = stage_w_max.min((hero_w * 2.12).floor());
    let panel_w = stage_w + 2.0 * side_chrome;
    Metrics {
        hero_w,
        hero_h,
        panel_w,
        stage_w,
        stage_h: hero_h + 2.0 * inset,
        inner_w: (panel_w - 2.0 * sp.pad_h).max(1.0),
        inset,
        pad_h: sp.pad_h,
        pad_top: sp.pad_top,
        pad_bottom: sp.pad_bottom,
        layout_gap: sp.layout_gap,
        filter_h,
        rail_h,
        footer_h,
        show_footer,
        font_scale,
        nav_btn_w: sp.nav_btn_w,
        nav_btn_h: sp.nav_btn_h,
        nav_gap: sp.nav_gap,
        nav_icon_size: sp.nav_icon_size,
    }
}

fn card_transform(delta: isize, metrics: &Metrics) -> CardTransform {
    let hero_w = metrics.hero_w;
    let abs_d = delta.unsigned_abs();
    let sign = delta.signum() as f32;
    let translate_x = match abs_d {
        0 => 0.0,
        1 => sign * hero_w * 0.58,
        _ => sign * (hero_w * 0.58 + (abs_d - 1) as f32 * hero_w * 0.32),
    };
    let (translate_y, scale, opacity) = match abs_d {
        0 => (0.0, 1.0, 1.0),
        1 => (10.0, 0.84, 1.0),
        2 => (20.0, 0.72, 1.0),
        3 => (28.0, 0.62, 0.45),
        _ => (28.0, 0.62, 0.25),
    };
    CardTransform {
        x: ((metrics.stage_w - hero_w) * 0.5).floor(),
        y: metrics.inset,
        translate_x,
        translate_y,
        scale,
        opacity,
        z_index: 100 - (abs_d as i32) * 10,
        abs_delta: abs_d,
        is_active: abs_d == 0,
    }
}

pub(super) type DispatchFn = Arc<dyn Fn(ThemePickerAction, &mut ComponentHost) + Send + Sync>;

pub(super) struct ViewCtx<'a> {
    pub(super) look: &'a KylverLook,
    pub(super) image_pool: &'a ScaledImagePool,
    pub(super) output_size: (f32, f32),
    pub(super) corner_radius: f32,
    pub(super) reduce_motion: bool,
    pub(super) is_light: bool,
    pub(super) dispatch: DispatchFn,
    pub(super) state_ref: &'a Arc<Mutex<ThemePickerState>>,
}

struct NavButtonSpec {
    key: &'static str,
    icon: IconName,
    tooltip: &'static str,
    action: ThemePickerAction,
    enabled: bool,
}

struct KeycapSpec {
    key: &'static str,
    label: Option<&'static str>,
    icon: Option<IconName>,
    font_scale: f32,
}

const FILTER_CARET_W: f32 = 2.0;
const FILTER_BORDER_W: f32 = 1.0;

fn render_filter_query(filter: &str, text_max_w: f32, metrics: &Metrics, vctx: &ViewCtx<'_>) -> El {
    let look = vctx.look;
    let single_line = filter.replace(['\r', '\n'], " ");
    let inner_h = (metrics.filter_h - 2.0 * FILTER_BORDER_W).max(1.0);
    row()
        .key("theme-filter-query-wrap")
        .h(inner_h)
        .clip_rounded(0.0)
        .gap(look.space.xxs)
        .items_center()
        .child(
            text(single_line)
                .key("theme-filter-text")
                .max_w(text_max_w)
                .font(body_font(
                    look,
                    FontSpec {
                        size: 13.0,
                        weight: 500.0,
                    },
                ))
                .color(look.text_strong)
                .ellipsis("\u{2026}"),
        )
        .child(
            el().key("theme-filter-caret")
                .size(FILTER_CARET_W, (15.0 * metrics.font_scale).ceil())
                .fill(look.kit.c.border_focus),
        )
}

fn render_filter_clear_button(
    clear_size: f32,
    chip_radius: f32,
    pad_right: f32,
    metrics: &Metrics,
    vctx: &ViewCtx<'_>,
) -> El {
    let look = vctx.look;
    let dispatch = Arc::clone(&vctx.dispatch);
    let icon_size = (12.0 * metrics.font_scale).ceil().min(24.0);
    el().key("theme-filter-clear")
        .role("button")
        .label("Clear search (Esc)")
        .size(clear_size, clear_size)
        .radius((chip_radius - pad_right).max(0.0))
        .center()
        .hover_fill(look.kit.c.hover)
        .on_press(move |host: &mut ComponentHost| {
            dispatch(ThemePickerAction::ClearFilter, host);
        })
        .child(icon_el(IconName::Close, icon_size, look.text_base))
}

fn render_filter_pill(state: &ThemePickerState, metrics: &Metrics, vctx: &ViewCtx<'_>) -> El {
    let look = vctx.look;
    let pad_left = look.space.sm + look.space.xxs;
    let pad_right = look.space.xs;
    let gap = look.space.xs + look.space.xxs;
    let search_icon = (13.0 * metrics.font_scale).ceil().min(22.0);
    let clear_size = (metrics.filter_h - 2.0 * pad_right).max(24.0);
    // Keep the active filter pill compact and bounded by the focused card width.
    let pill_max_w = metrics.inner_w.min(metrics.hero_w);
    let overhead = pad_left
        + search_icon
        + gap
        + look.space.xxs
        + FILTER_CARET_W
        + gap
        + clear_size
        + pad_right
        + 2.0 * FILTER_BORDER_W;
    let text_max_w = (pill_max_w - overhead).max(1.0);
    let chip_radius = resolve_radius(vctx.corner_radius, (metrics.filter_h * 0.5).floor());
    row()
        .key("theme-filter-pill")
        .h(metrics.filter_h)
        .max_w(pill_max_w)
        .pl(pad_left)
        .pr(pad_right)
        .gap(gap)
        .items_center()
        .fill(look.bg_raised)
        .border(FILTER_BORDER_W, look.text_muted)
        .radius(chip_radius)
        .child(el().key("theme-filter-icon").center().child(icon_el(
            IconName::Search,
            search_icon,
            look.text_base,
        )))
        .child(render_filter_query(
            &state.filter,
            text_max_w,
            metrics,
            vctx,
        ))
        .child(render_filter_clear_button(
            clear_size,
            chip_radius,
            pad_right,
            metrics,
            vctx,
        ))
}

fn render_nav_button(spec: NavButtonSpec, metrics: &Metrics, vctx: &ViewCtx<'_>) -> El {
    let look = vctx.look;
    let (border_c, icon_c, opacity) = if spec.enabled {
        (look.text_muted, look.text_strong, 1.0)
    } else {
        (look.border_base, look.text_muted, 0.45)
    };
    let mut btn = el()
        .key(spec.key)
        .size(metrics.nav_btn_w, metrics.nav_btn_h)
        .radius(resolve_radius(vctx.corner_radius, 8.0))
        .fill(look.bg_raised)
        .border(1.0, border_c)
        .opacity(opacity)
        .center()
        .child(icon_el(spec.icon, metrics.nav_icon_size, icon_c));
    if spec.enabled {
        let dispatch = Arc::clone(&vctx.dispatch);
        btn = btn
            .label(spec.tooltip)
            .hover_fill(look.kit.c.hover)
            .on_press(move |host: &mut ComponentHost| {
                dispatch(spec.action.clone(), host);
            });
    }
    btn
}

struct DotItemSpec<'a> {
    idx: usize,
    name: &'a str,
    active: bool,
    dot_motion: rune::Spring,
}

fn render_dot_item(spec: DotItemSpec<'_>, vctx: &ViewCtx<'_>) -> El {
    let DotItemSpec {
        idx,
        name,
        active,
        dot_motion,
    } = spec;
    if active {
        return el()
            .key("theme-dot-active-slot")
            .size(DOT_TARGET_SIZE, DOT_TARGET_SIZE)
            .center()
            .child(
                el().key("theme-dot-active")
                    .label(format!("{name}, selected"))
                    .size(ACTIVE_DOT_SIZE, ACTIVE_DOT_SIZE)
                    .radius(999.0)
                    .fill(vctx.look.accent)
                    .motion(dot_motion),
            );
    }
    let dispatch = Arc::clone(&vctx.dispatch);
    el().key(format!("theme-dot:{}", idx + 1))
        .label(format!("Go to {name}, not selected"))
        .size(DOT_TARGET_SIZE, DOT_TARGET_SIZE)
        .center()
        .on_press(move |host: &mut ComponentHost| {
            dispatch(ThemePickerAction::SelectDot(idx), host);
        })
        .child(
            el().key(format!("theme-dot-mark:{}", idx + 1))
                .size(DOT_MARK_SIZE, DOT_MARK_SIZE)
                .radius(999.0)
                .fill(vctx.look.text_muted),
        )
}

fn render_dot_rail(state: &ThemePickerState, metrics: &Metrics, vctx: &ViewCtx<'_>) -> El {
    let count = state.filtered.len();
    let current_display = if count > 0 { state.selected + 1 } else { 0 };
    let count_label = format!("{current_display} of {count}");
    let count_slot_w = ((metrics.inner_w * 0.25).floor())
        .min(52.0_f32.max(((count_label.len() as f32 * 7.5 + 8.0) * metrics.font_scale).ceil()));
    let dots_max_w = DOT_TARGET_SIZE.max(metrics.inner_w - 2.0 * count_slot_w - 16.0);
    let dot_motion = reflow_motion(vctx.reduce_motion);
    let mut dots = row()
        .key("theme-dots-group")
        .grow(1.0)
        .gap(DOT_GAP)
        .center();
    if count > 0 {
        let (win_start, win_end) = dot_window(DotWindowSpec {
            count,
            selected: state.selected,
            max_width: dots_max_w,
        });
        for idx in win_start..win_end {
            let name = &state.filtered[idx].name;
            dots = dots.child(render_dot_item(
                DotItemSpec {
                    idx,
                    name,
                    active: idx == state.selected,
                    dot_motion,
                },
                vctx,
            ));
        }
    }
    row()
        .key("theme-dot-rail")
        .size(metrics.inner_w, metrics.rail_h)
        .px(RAIL_PAD_H)
        .items_center()
        .justify_between()
        .child(el().size(count_slot_w, 1.0))
        .child(dots)
        .child(
            el().w(count_slot_w).items_end().justify_center().child(
                text(count_label)
                    .key("theme-count-label")
                    .font(body_font(
                        vctx.look,
                        FontSpec {
                            size: 12.0,
                            weight: 400.0,
                        },
                    ))
                    .color(vctx.look.text_base),
            ),
        )
}

fn render_keycap(spec: KeycapSpec, vctx: &ViewCtx<'_>) -> El {
    let look = vctx.look;
    let content = match spec.icon {
        Some(name) => icon_el(
            name,
            18.0_f32.min((14.0 * spec.font_scale).ceil()),
            look.text_strong,
        ),
        None => text(spec.label.unwrap_or(""))
            .font(body_font(
                look,
                FontSpec {
                    size: 12.0,
                    weight: 500.0,
                },
            ))
            .color(look.text_strong),
    };
    row()
        .key(spec.key)
        .fill(bg_deep(look))
        .border(1.0, look.text_muted)
        .radius(resolve_radius(vctx.corner_radius, 5.0))
        .min_w((28.0 * spec.font_scale).ceil())
        .h((26.0 * spec.font_scale).ceil())
        .px(8.0)
        .py(2.0)
        .center()
        .child(content)
}

struct HintGroupSpec {
    key: &'static str,
    label: &'static str,
    opacity: f32,
}

fn hint_group(spec: HintGroupSpec, caps: El, look: &KylverLook) -> El {
    row()
        .key(spec.key)
        .items_center()
        .gap(8.0)
        .opacity(spec.opacity)
        .child(caps)
        .child(
            text(spec.label)
                .font(body_font(
                    look,
                    FontSpec {
                        size: 12.0,
                        weight: 400.0,
                    },
                ))
                .color(look.text_base),
        )
}

fn render_browse_caps(font_scale: f32, vctx: &ViewCtx<'_>) -> El {
    row()
        .items_center()
        .gap(4.0)
        .child(render_keycap(
            KeycapSpec {
                key: "theme-key-left",
                label: None,
                icon: Some(IconName::ArrowLeft),
                font_scale,
            },
            vctx,
        ))
        .child(render_keycap(
            KeycapSpec {
                key: "theme-key-right",
                label: None,
                icon: Some(IconName::ArrowRight),
                font_scale,
            },
            vctx,
        ))
}

fn render_footer_hints(state: &ThemePickerState, metrics: &Metrics, vctx: &ViewCtx<'_>) -> El {
    let total = state.filtered.len();
    let esc_label = if state.filter.is_empty() {
        "Cancel"
    } else {
        "Clear search"
    };
    let browse_caps = render_browse_caps(metrics.font_scale, vctx);
    let enter_cap = render_keycap(
        KeycapSpec {
            key: "theme-key-enter",
            label: Some("Enter"),
            icon: None,
            font_scale: metrics.font_scale,
        },
        vctx,
    );
    let esc_cap = render_keycap(
        KeycapSpec {
            key: "theme-key-esc",
            label: Some("Esc"),
            icon: None,
            font_scale: metrics.font_scale,
        },
        vctx,
    );
    let mut hints = row()
        .key("theme-footer-hints")
        .size(metrics.inner_w, metrics.footer_h)
        .items_center()
        .justify_between()
        .gap(if metrics.inner_w < 380.0 { 6.0 } else { 12.0 });
    if metrics.inner_w >= 380.0 {
        hints = hints.child(hint_group(
            HintGroupSpec {
                key: "theme-hint-browse",
                label: "Browse",
                opacity: if total > 1 { 1.0 } else { 0.45 },
            },
            browse_caps,
            vctx.look,
        ));
    }
    hints
        .child(hint_group(
            HintGroupSpec {
                key: "theme-hint-apply",
                label: "Apply",
                opacity: if total > 0 { 1.0 } else { 0.45 },
            },
            enter_cap,
            vctx.look,
        ))
        .child(hint_group(
            HintGroupSpec {
                key: "theme-hint-escape",
                label: esc_label,
                opacity: 1.0,
            },
            esc_cap,
            vctx.look,
        ))
}

fn render_empty_clear_button(vctx: &ViewCtx<'_>) -> El {
    let look = vctx.look;
    let dispatch = Arc::clone(&vctx.dispatch);
    el().key("theme-empty-clear")
        .px(12.0)
        .py(6.0)
        .radius(resolve_radius(vctx.corner_radius, 6.0))
        .fill(look.bg_base)
        .border(1.0, look.text_muted)
        .hover_fill(look.kit.c.hover)
        .on_press(move |host: &mut ComponentHost| {
            dispatch(ThemePickerAction::ClearFilter, host);
        })
        .child(
            text("Clear search")
                .font(body_font(
                    look,
                    FontSpec {
                        size: 12.0,
                        weight: 500.0,
                    },
                ))
                .color(look.text_strong),
        )
}

fn render_empty_state(state: &ThemePickerState, metrics: &Metrics, vctx: &ViewCtx<'_>) -> El {
    let look = vctx.look;
    let has_query = !state.filter.is_empty();
    let msg = if has_query {
        "No matching themes"
    } else {
        "No themes found"
    };
    let empty_w = 360.0_f32.min((metrics.stage_w - 24.0).max(200.0));
    let empty_h = 148.0_f32.min((metrics.stage_h - 16.0).max(96.0));
    let mut card = col()
        .key("theme-empty-state")
        .absolute(
            ((metrics.stage_w - empty_w) * 0.5).floor(),
            ((metrics.stage_h - empty_h) * 0.5).floor(),
        )
        .size(empty_w, empty_h)
        .px(20.0)
        .py(16.0)
        .gap(8.0)
        .center()
        .fill(look.bg_raised)
        .border(1.0, look.border_base)
        .radius(resolve_radius(vctx.corner_radius, 12.0))
        .child(
            text(msg)
                .key("theme-empty-label")
                .font(body_font(
                    look,
                    FontSpec {
                        size: 15.0,
                        weight: 600.0,
                    },
                ))
                .color(look.text_strong),
        );
    if has_query {
        card = card
            .child(
                text(format!("No themes match \"{}\"", state.filter))
                    .key("theme-empty-query")
                    .max_w(empty_w - 40.0)
                    .font(body_font(
                        look,
                        FontSpec {
                            size: 12.0,
                            weight: 400.0,
                        },
                    ))
                    .color(look.text_base)
                    .ellipsis("\u{2026}"),
            )
            .child(render_empty_clear_button(vctx));
    }
    card
}

struct ConfirmButtonSpec {
    key: &'static str,
    label: &'static str,
    fill: Color,
    fg: Color,
    border: Color,
    action: ThemePickerAction,
}

fn confirm_button(spec: ConfirmButtonSpec, vctx: &ViewCtx<'_>) -> El {
    let dispatch = Arc::clone(&vctx.dispatch);
    el().key(spec.key)
        .px(14.0)
        .py(7.0)
        .radius(resolve_radius(vctx.corner_radius, 6.0))
        .fill(spec.fill)
        .border(1.0, spec.border)
        .on_press(move |host: &mut ComponentHost| {
            dispatch(spec.action.clone(), host);
        })
        .child(
            text(spec.label)
                .font(body_font(
                    vctx.look,
                    FontSpec {
                        size: 12.0,
                        weight: 600.0,
                    },
                ))
                .color(spec.fg),
        )
}

fn confirm_button_row(choice: ConfirmChoice, vctx: &ViewCtx<'_>) -> El {
    let look = vctx.look;
    let cancel_active = choice == ConfirmChoice::Cancel;
    let delete_active = choice == ConfirmChoice::Delete;
    let cancel_btn = confirm_button(
        ConfirmButtonSpec {
            key: "theme-delete-cancel",
            label: "Cancel",
            fill: if cancel_active {
                look.accent
            } else {
                Color::TRANSPARENT
            },
            fg: if cancel_active {
                look.bg_base
            } else {
                look.text_strong
            },
            border: look.border_base,
            action: ThemePickerAction::ConfirmDeleteCancel,
        },
        vctx,
    );
    let delete_btn = confirm_button(
        ConfirmButtonSpec {
            key: "theme-delete-apply",
            label: "Delete",
            fill: if delete_active {
                look.text_danger
            } else {
                look.bg_raised
            },
            fg: if delete_active {
                look.bg_base
            } else {
                look.text_danger
            },
            border: look.text_danger,
            action: ThemePickerAction::ConfirmDeleteApply,
        },
        vctx,
    );
    row()
        .key("theme-delete-actions")
        .gap(10.0)
        .center()
        .child(cancel_btn)
        .child(delete_btn)
}

fn render_delete_confirm(
    target: &ThemeCatalogEntry,
    choice: ConfirmChoice,
    vctx: &ViewCtx<'_>,
) -> El {
    let look = vctx.look;
    let panel = col()
        .key("theme-delete-confirm")
        .w(340.0)
        .px(24.0)
        .py(20.0)
        .gap(16.0)
        .center()
        .fill(look.bg_base)
        .border(1.0, look.border_base)
        .radius(resolve_radius(vctx.corner_radius, 12.0))
        .paint_order(200)
        .on_press(|_: &mut ComponentHost| {})
        .child(
            text(format!("Remove \"{}\"?", target.name))
                .key("theme-delete-title")
                .font(body_font(
                    look,
                    FontSpec {
                        size: 15.0,
                        weight: 600.0,
                    },
                ))
                .color(look.text_strong)
                .wrap(),
        )
        .child(confirm_button_row(choice, vctx));
    apply_panel_surface_effects(panel, look)
}

fn build_carousel_stage(state: &ThemePickerState, metrics: &Metrics, vctx: &ViewCtx<'_>) -> El {
    let total = state.filtered.len();
    let selected = if total > 0 {
        state.selected.min(total - 1)
    } else {
        0
    };
    let fade = 40.0_f32.min(((metrics.stage_w - metrics.hero_w) * 0.5).floor().max(0.0));
    let wheel_dispatch = Arc::clone(&vctx.dispatch);
    let drag_dispatch = Arc::clone(&vctx.dispatch);
    let mut stage = el()
        .key("theme-carousel-stage")
        .size(metrics.stage_w, metrics.stage_h)
        .clip_rounded(0.0)
        .clip_fade(fade, 0.0, fade, 0.0)
        .paint_order(10)
        .on_drag(
            move |host: &mut ComponentHost, drag: &mut rune::Drag, _tx: &mut rune::Tx| {
                let action = match drag.phase {
                    rune::Phase::Down => ThemePickerAction::DragDown,
                    rune::Phase::Move => ThemePickerAction::DragMove(drag.dx),
                    rune::Phase::Up => ThemePickerAction::DragUp { cancelled: false },
                };
                drag_dispatch(action, host);
                host.dispatch(ShellAction::RequestRedraw);
            },
        )
        .on_wheel(
            move |host: &mut ComponentHost, ev: rune::WheelEvent, _tx: &mut rune::Tx| {
                let dir = wheel_direction(&ev);
                if dir == 0 {
                    return false;
                }
                wheel_dispatch(ThemePickerAction::Wheel(dir), host);
                host.dispatch(ShellAction::RequestRedraw);
                true
            },
        );
    if total == 0 {
        return stage.child(render_empty_state(state, metrics, vctx));
    }
    let first = selected.saturating_sub(VISIBLE_RADIUS);
    let last = (selected + VISIBLE_RADIUS).min(total - 1);
    for idx in first..=last {
        let entry = &state.filtered[idx];
        let transform = card_transform(idx as isize - selected as isize, metrics);
        let click_dispatch = Arc::clone(&vctx.dispatch);
        stage = stage.child(render_theme_card(
            entry,
            transform,
            ThemeCardCtx {
                look: vctx.look,
                image_pool: vctx.image_pool,
                allow_direct_fallback: &state.allow_direct_fallback,
                corner_radius: vctx.corner_radius,
                reduce_motion: vctx.reduce_motion,
                is_light: vctx.is_light,
                hero_w: metrics.hero_w,
                hero_h: metrics.hero_h,
                on_click: Box::new(move |host: &mut ComponentHost| {
                    click_dispatch(ThemePickerAction::ClickCard(idx), host);
                }),
            },
        ));
    }
    stage
}

fn render_stage_row(state: &ThemePickerState, metrics: &Metrics, vctx: &ViewCtx<'_>) -> El {
    let total = state.filtered.len();
    let selected = if total > 0 {
        state.selected.min(total - 1)
    } else {
        0
    };
    let stage = build_carousel_stage(state, metrics, vctx);
    let mut viewport = el()
        .key("theme-carousel-viewport")
        .size(metrics.stage_w, metrics.stage_h);
    if state.diffuse_backdrop && total > 0 {
        viewport = viewport.child(render_diffuse_backdrop(DiffuseBackdropSpec {
            key: "theme-carousel-diffuse-backdrop",
            hero_w: metrics.hero_w,
            hero_h: metrics.hero_h,
            stage_w: metrics.stage_w,
            inset: metrics.inset,
            is_light: vctx.is_light,
        }));
    }
    row()
        .key("theme-carousel-stage-wrap")
        .size(metrics.inner_w, metrics.stage_h)
        .gap(metrics.nav_gap)
        .items_center()
        .justify_between()
        .child(render_nav_button(
            NavButtonSpec {
                key: "theme-nav-prev",
                icon: IconName::ChevronLeft,
                tooltip: "Previous theme",
                action: ThemePickerAction::Step(-1),
                enabled: total > 0 && selected > 0,
            },
            metrics,
            vctx,
        ))
        .child(viewport.child(stage))
        .child(render_nav_button(
            NavButtonSpec {
                key: "theme-nav-next",
                icon: IconName::ChevronRight,
                tooltip: "Next theme",
                action: ThemePickerAction::Step(1),
                enabled: total > 0 && selected + 1 < total,
            },
            metrics,
            vctx,
        ))
}

pub(super) fn render_theme_picker(vctx: &ViewCtx<'_>) -> El {
    let state = vctx
        .state_ref
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let has_filter = !state.filter.is_empty();
    let metrics = compute_metrics(vctx.output_size, vctx.look.font_scale(), has_filter);
    if let Ok(mut guard) = vctx.state_ref.lock() {
        guard.last_hero_w = metrics.hero_w;
    }
    let mut layout = col()
        .key("theme-picker-layout")
        .w(metrics.panel_w)
        .pt(metrics.pad_top)
        .pr(metrics.pad_h)
        .pb(metrics.pad_bottom)
        .pl(metrics.pad_h)
        .center()
        .gap(metrics.layout_gap)
        .fill(vctx.look.bg_base)
        .border(1.0, vctx.look.border_base)
        .radius(resolve_radius(vctx.corner_radius, 14.0));
    if has_filter {
        layout = layout.child(render_filter_pill(&state, &metrics, vctx));
    }
    layout = layout
        .child(render_stage_row(&state, &metrics, vctx))
        .child(render_dot_rail(&state, &metrics, vctx));
    if metrics.show_footer {
        layout = layout
            .child(
                el().key("theme-footer-sep")
                    .size(metrics.inner_w, 1.0)
                    .fill(vctx.look.border_base),
            )
            .child(render_footer_hints(&state, &metrics, vctx));
    }
    let mut root = el()
        .key("theme-picker-root")
        .center()
        .child(apply_panel_surface_effects(layout, vctx.look));
    if let Some(target) = state.confirm_delete.as_ref() {
        let dismiss_dispatch = Arc::clone(&vctx.dispatch);
        root = root.child(
            el().key("theme-delete-overlay")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .radius(resolve_radius(vctx.corner_radius, 14.0))
                .fill(vctx.look.fill.panel_scrim)
                .center()
                .paint_order(190)
                .on_press(move |host: &mut ComponentHost| {
                    dismiss_dispatch(ThemePickerAction::ConfirmDeleteCancel, host);
                })
                .child(render_delete_confirm(target, state.confirm_choice, vctx)),
        );
    }
    root
}
