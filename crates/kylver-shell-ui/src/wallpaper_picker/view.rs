// SPDX-License-Identifier: MIT

use std::sync::{Arc, Mutex};

use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_shell_core::{ComponentHost, ShellAction};
use kylver_tokens::WallpaperMode;
use rune::{El, col, el, row, text};

use super::card::{CardDescription, WallpaperCardCtx, entry_description, render_wallpaper_card};
use super::state::{WallpaperPickerAction, WallpaperPickerState};
use crate::luau_renderer::ScaledImagePool;
use crate::picker_common::{
    CardTransform, DOT_GAP, DOT_MARK_SIZE, DOT_TARGET_SIZE, DiffuseBackdropSpec, DotWindowSpec,
    FontSpec, RAIL_PAD_H, apply_panel_surface_effects, bg_deep, body_font, dot_window, pill_radius,
    positive_or, reflow_motion, render_diffuse_backdrop, resolve_radius, wheel_direction,
};

const VISIBLE_RADIUS: usize = 4;
const ACTIVE_DOT_W: f32 = 22.0;
const ACTIVE_DOT_H: f32 = 6.0;
const RAIL_HEIGHT: f32 = DOT_TARGET_SIZE;
const RAIL_GAP: f32 = 12.0;
const DEFAULT_WALLPAPER_DIR_HINT: &str = "~/.config/kylver/wallpapers";

#[derive(Clone, Copy, Debug)]
struct Metrics {
    hero_w: f32,
    hero_h: f32,
    stage_w: f32,
    stage_h: f32,
    inset: f32,
}

fn compute_metrics(output_size: (f32, f32), has_rail: bool, extra_h: f32) -> Metrics {
    let mon_w = positive_or(output_size.0, 1920.0);
    let mon_h = positive_or(output_size.1, 1080.0);
    let max_w = (mon_w * 0.94).floor();
    let rail_h = if has_rail {
        RAIL_GAP + RAIL_HEIGHT
    } else {
        0.0
    };
    let max_h = (mon_h * 0.85).floor() - rail_h - extra_h;
    let preferred_w = (mon_w * 0.40).clamp(440.0, 660.0);
    let hero_w = preferred_w
        .min(max_w * 0.8)
        .min((max_h - 24.0) * 16.0 / 9.0)
        .floor()
        .max(1.0);
    let hero_h = (hero_w * 9.0 / 16.0).round().max(1.0);
    let inset = ((max_h - hero_h) / 3.0).floor().clamp(8.0, 24.0);
    Metrics {
        hero_w,
        hero_h,
        stage_w: max_w.min((hero_w * 2.55).floor()),
        stage_h: hero_h + 3.0 * inset,
        inset,
    }
}

fn card_transform(delta: isize, metrics: &Metrics) -> CardTransform {
    let hero_w = metrics.hero_w;
    let abs_d = delta.unsigned_abs();
    let sign = delta.signum() as f32;
    let translate_x = match abs_d {
        0 => 0.0,
        1 => sign * hero_w * 0.64,
        _ => sign * (hero_w * 0.64 + (abs_d - 1) as f32 * hero_w * 0.44),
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

pub(super) type DispatchFn = Arc<dyn Fn(WallpaperPickerAction, &mut ComponentHost) + Send + Sync>;

pub(super) struct ViewCtx<'a> {
    pub(super) look: &'a KylverLook,
    pub(super) image_pool: &'a ScaledImagePool,
    pub(super) output_size: (f32, f32),
    pub(super) corner_radius: f32,
    pub(super) reduce_motion: bool,
    pub(super) is_light: bool,
    pub(super) dispatch: DispatchFn,
    pub(super) state_ref: &'a Arc<Mutex<WallpaperPickerState>>,
}

struct PillSpec {
    key: String,
    label: String,
    active: bool,
    action: WallpaperPickerAction,
}

struct EmptyButtonSpec {
    key: &'static str,
    label: &'static str,
    icon: Option<IconName>,
    primary: bool,
    action: WallpaperPickerAction,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OutputStripKind {
    None,
    Selector,
    SelectorUnavailable,
    Unavailable,
}

fn output_strip_kind(state: &WallpaperPickerState) -> OutputStripKind {
    if state.mode != WallpaperMode::PerMonitor {
        return OutputStripKind::None;
    }
    if !state.outputs.is_empty() {
        return OutputStripKind::Selector;
    }
    let has_fb = state
        .fallback_output
        .as_deref()
        .is_some_and(|s| !s.is_empty());
    if !state.outputs_available && has_fb {
        OutputStripKind::SelectorUnavailable
    } else {
        OutputStripKind::Unavailable
    }
}

fn output_strip_extra_height(kind: OutputStripKind) -> f32 {
    match kind {
        OutputStripKind::Selector => 42.0,
        OutputStripKind::SelectorUnavailable => 72.0,
        OutputStripKind::Unavailable => 30.0,
        OutputStripKind::None => 0.0,
    }
}

struct DotItemSpec {
    idx: usize,
    selected: usize,
    dot_motion: rune::Spring,
}

fn render_dot_item(state: &WallpaperPickerState, spec: DotItemSpec, vctx: &ViewCtx<'_>) -> El {
    let DotItemSpec {
        idx,
        selected,
        dot_motion,
    } = spec;
    let entry = &state.wallpapers[idx];
    let desc = entry_description(CardDescription {
        entry,
        index: idx,
        count: state.wallpapers.len(),
        selected: idx == selected,
        applied: state.is_applied(entry),
    });
    let dot_r = pill_radius(vctx.corner_radius);
    if idx == selected {
        return el()
            .key("wp-dot-active-slot")
            .size(DOT_TARGET_SIZE, DOT_TARGET_SIZE)
            .center()
            .child(
                el().key("wp-dot-active")
                    .label(desc)
                    .size(ACTIVE_DOT_W, ACTIVE_DOT_H)
                    .radius(dot_r)
                    .fill(vctx.look.accent)
                    .motion(dot_motion),
            );
    }
    let dispatch = Arc::clone(&vctx.dispatch);
    el().key(format!("wp-dot:{}", idx + 1))
        .label(format!("Go to {desc}"))
        .size(DOT_TARGET_SIZE, DOT_TARGET_SIZE)
        .center()
        .on_press(move |host: &mut ComponentHost| {
            dispatch(WallpaperPickerAction::SelectDot(idx), host);
        })
        .child(
            el().key(format!("wp-dot-mark:{}", idx + 1))
                .size(DOT_MARK_SIZE, DOT_MARK_SIZE)
                .radius(dot_r)
                .fill(vctx.look.text_muted)
                .opacity(0.45),
        )
}

fn render_dot_rail(
    state: &WallpaperPickerState,
    selected: usize,
    stage_w: f32,
    vctx: &ViewCtx<'_>,
) -> Option<El> {
    let count = state.wallpapers.len();
    if count <= 1 {
        return None;
    }
    let dot_motion = reflow_motion(vctx.reduce_motion);
    let (win_start, win_end) = dot_window(DotWindowSpec {
        count,
        selected,
        max_width: stage_w,
    });
    let mut rail = row()
        .key("wp-dot-rail")
        .h(RAIL_HEIGHT)
        .gap(DOT_GAP)
        .px(RAIL_PAD_H)
        .center();
    for idx in win_start..win_end {
        rail = rail.child(render_dot_item(
            state,
            DotItemSpec {
                idx,
                selected,
                dot_motion,
            },
            vctx,
        ));
    }
    Some(rail)
}

fn render_pill_button(spec: PillSpec, vctx: &ViewCtx<'_>) -> El {
    let look = vctx.look;
    let dispatch = Arc::clone(&vctx.dispatch);
    let (bg, fg, weight) = if spec.active {
        (look.accent, look.bg_base, 600.0)
    } else {
        (look.bg_raised, look.text_base, 400.0)
    };
    let mut btn = el()
        .key(spec.key)
        .px(12.0)
        .py(5.0)
        .radius(pill_radius(vctx.corner_radius))
        .fill(bg)
        .on_press(move |host: &mut ComponentHost| {
            dispatch(spec.action.clone(), host);
        })
        .child(
            text(spec.label)
                .font(body_font(look, FontSpec { size: 12.0, weight }))
                .color(fg),
        );
    if !spec.active {
        btn = btn.border(1.0, look.border_base);
    }
    btn
}

fn pill_strip(key: &'static str, vctx: &ViewCtx<'_>) -> El {
    row()
        .key(key)
        .gap(6.0)
        .center()
        .px(8.0)
        .py(4.0)
        .radius(resolve_radius(vctx.corner_radius, 12.0))
        .fill(vctx.look.bg_base)
}

fn render_output_selector_row(names: &[String], active: Option<&str>, vctx: &ViewCtx<'_>) -> El {
    let mut strip = pill_strip("wp-output-selector", vctx).child(render_pill_button(
        PillSpec {
            key: "wp-target:all".to_owned(),
            label: "All".to_owned(),
            active: active == Some("all"),
            action: WallpaperPickerAction::SetTargetOutput("all".to_owned()),
        },
        vctx,
    ));
    for name in names {
        strip = strip.child(render_pill_button(
            PillSpec {
                key: format!("wp-target:{name}"),
                label: name.clone(),
                active: active == Some(name.as_str()),
                action: WallpaperPickerAction::SetTargetOutput(name.clone()),
            },
            vctx,
        ));
    }
    apply_panel_surface_effects(strip, vctx.look)
}

fn render_output_unavailable_note(message: &'static str, vctx: &ViewCtx<'_>) -> El {
    let note = row()
        .key("wp-output-unavailable")
        .center()
        .px(10.0)
        .py(4.0)
        .radius(resolve_radius(vctx.corner_radius, 10.0))
        .fill(vctx.look.bg_base)
        .child(
            text(message)
                .font(body_font(
                    vctx.look,
                    FontSpec {
                        size: 11.0,
                        weight: 400.0,
                    },
                ))
                .color(vctx.look.text_muted),
        );
    apply_panel_surface_effects(note, vctx.look)
}

fn render_mode_switch_row(mode: WallpaperMode, vctx: &ViewCtx<'_>) -> El {
    let row_el = pill_strip("wp-mode-switch", vctx)
        .child(render_pill_button(
            PillSpec {
                key: "wp-mode:same".to_owned(),
                label: "Same".to_owned(),
                active: mode == WallpaperMode::Same,
                action: WallpaperPickerAction::SetMode(WallpaperMode::Same),
            },
            vctx,
        ))
        .child(render_pill_button(
            PillSpec {
                key: "wp-mode:per-monitor".to_owned(),
                label: "Per Monitor".to_owned(),
                active: mode == WallpaperMode::PerMonitor,
                action: WallpaperPickerAction::SetMode(WallpaperMode::PerMonitor),
            },
            vctx,
        ))
        .child(render_pill_button(
            PillSpec {
                key: "wp-mode:span".to_owned(),
                label: "Span".to_owned(),
                active: mode == WallpaperMode::Span,
                action: WallpaperPickerAction::SetMode(WallpaperMode::Span),
            },
            vctx,
        ));
    apply_panel_surface_effects(row_el, vctx.look)
}

fn render_library_action_row(state: &WallpaperPickerState, vctx: &ViewCtx<'_>) -> Option<El> {
    if !state.can_choose_image && !state.can_open_folder {
        return None;
    }
    let mut action_row = pill_strip("wp-library-actions", vctx);
    if state.can_choose_image {
        action_row = action_row.child(render_pill_button(
            PillSpec {
                key: "wp-action:choose-image".to_owned(),
                label: "Choose Image".to_owned(),
                active: false,
                action: WallpaperPickerAction::ChooseImage,
            },
            vctx,
        ));
    }
    if state.can_open_folder {
        action_row = action_row.child(render_pill_button(
            PillSpec {
                key: "wp-action:open-folder".to_owned(),
                label: "Open Folder".to_owned(),
                active: false,
                action: WallpaperPickerAction::OpenFolder,
            },
            vctx,
        ));
    }
    Some(apply_panel_surface_effects(action_row, vctx.look))
}

fn render_output_strip(state: &WallpaperPickerState, vctx: &ViewCtx<'_>) -> Option<El> {
    match output_strip_kind(state) {
        OutputStripKind::Selector => {
            let names: Vec<String> = state.outputs.iter().map(|o| o.name.clone()).collect();
            Some(render_output_selector_row(
                &names,
                state.target_output.as_deref(),
                vctx,
            ))
        }
        OutputStripKind::SelectorUnavailable => state.fallback_output.clone().map(|fb| {
            col()
                .center()
                .gap(6.0)
                .child(render_output_selector_row(
                    &[fb],
                    state.target_output.as_deref(),
                    vctx,
                ))
                .child(render_output_unavailable_note(
                    "Output list unavailable",
                    vctx,
                ))
        }),
        OutputStripKind::Unavailable => {
            let msg = if state.outputs_available {
                "No independent displays available \u{2014} changes apply to all displays."
            } else {
                "Output list unavailable \u{2014} changes apply to all displays."
            };
            Some(render_output_unavailable_note(msg, vctx))
        }
        OutputStripKind::None => None,
    }
}

fn render_mode_controls(state: &WallpaperPickerState, vctx: &ViewCtx<'_>, mon_w: f32) -> El {
    let mode_row = render_mode_switch_row(state.mode, vctx);
    let mut container = col().key("wp-mode-controls").center().gap(6.0);
    match render_library_action_row(state, vctx) {
        Some(action_row) if mon_w >= 600.0 => {
            container = container.child(
                row()
                    .key("wp-controls-bar")
                    .gap(8.0)
                    .center()
                    .child(mode_row)
                    .child(action_row),
            );
        }
        Some(action_row) => container = container.child(mode_row).child(action_row),
        None => container = container.child(mode_row),
    }
    match render_output_strip(state, vctx) {
        Some(strip) => container.child(strip),
        None => container,
    }
}

fn empty_state_copy(can_choose: bool, can_open: bool) -> (&'static str, &'static str) {
    match (can_choose, can_open) {
        (false, false) => (
            "No wallpaper folders configured",
            "File actions unavailable. Add an image to this folder and reopen the picker.",
        ),
        (true, true) => (
            "Wallpaper folder is empty",
            "Choose an image or add one to this folder.",
        ),
        (false, true) => (
            "Wallpaper folder is empty",
            "Image picker unavailable. Open this folder to add an image, or add one and reopen the picker.",
        ),
        (true, false) => (
            "Wallpaper folder is empty",
            "Folder opening unavailable. Choose an image to add it to your wallpaper folder.",
        ),
    }
}

fn render_empty_button(spec: EmptyButtonSpec, vctx: &ViewCtx<'_>) -> El {
    let look = vctx.look;
    let dispatch = Arc::clone(&vctx.dispatch);
    let (bg, fg) = if spec.primary {
        (look.accent, look.bg_base)
    } else {
        (look.bg_bar, look.text_strong)
    };
    let mut inner = row().gap(6.0).center();
    if let Some(name) = spec.icon {
        inner = inner.child(icon_el(name, 14.0, fg));
    }
    inner = inner.child(
        text(spec.label)
            .font(body_font(
                look,
                FontSpec {
                    size: 12.0,
                    weight: 500.0,
                },
            ))
            .color(fg),
    );
    let mut btn = el()
        .key(spec.key)
        .label(spec.label)
        .px(12.0)
        .py(7.0)
        .min_w(if spec.key == "wp-empty-close" {
            76.0
        } else {
            0.0
        })
        .radius(resolve_radius(vctx.corner_radius, 6.0))
        .fill(bg)
        .center()
        .on_press(move |host: &mut ComponentHost| {
            dispatch(spec.action.clone(), host);
        })
        .child(inner);
    if !spec.primary {
        btn = btn.border(1.0, look.text_muted);
    }
    btn
}

fn empty_state_header(title: &'static str, copy: &'static str, look: &KylverLook) -> El {
    let title_font = body_font(
        look,
        FontSpec {
            size: 15.0,
            weight: 700.0,
        },
    );
    let copy_font = body_font(
        look,
        FontSpec {
            size: 13.0,
            weight: 400.0,
        },
    );
    col()
        .key("wp-empty-header")
        .gap(6.0)
        .items_stretch()
        .child(
            text(title)
                .key("wp-empty-label")
                .font(title_font)
                .color(look.text_strong)
                .wrap(),
        )
        .child(
            text(copy)
                .key("wp-empty-copy")
                .font(copy_font)
                .color(look.text_base)
                .wrap(),
        )
}

fn empty_state_path_box(hint_text: String, vctx: &ViewCtx<'_>) -> El {
    let look = vctx.look;
    let hint_font = body_font(
        look,
        FontSpec {
            size: 13.0,
            weight: 400.0,
        },
    );
    row()
        .key("wp-empty-path-box")
        .fill(bg_deep(look))
        .border(1.0, look.text_muted)
        .radius(resolve_radius(vctx.corner_radius, 8.0))
        .px(12.0)
        .py(10.0)
        .gap(8.0)
        .items_center()
        .child(el().key("wp-empty-path-icon").center().child(icon_el(
            IconName::Folder,
            16.0,
            look.text_muted,
        )))
        .child(
            text(hint_text)
                .key("wp-empty-hint")
                .grow(1.0)
                .min_w(0.0)
                .font(hint_font)
                .color(look.text_base)
                .wrap(),
        )
}

fn empty_state_body(state: &WallpaperPickerState, vctx: &ViewCtx<'_>) -> El {
    let (title, copy) = empty_state_copy(state.can_choose_image, state.can_open_folder);
    let hint_dirs = if !state.user_wallpaper_dirs.is_empty() {
        &state.user_wallpaper_dirs
    } else {
        &state.wallpaper_dirs
    };
    let hint_text = if hint_dirs.is_empty() {
        DEFAULT_WALLPAPER_DIR_HINT.to_owned()
    } else {
        hint_dirs.join("\n")
    };
    col()
        .key("wp-empty-body")
        .pt(20.0)
        .pr(21.0)
        .pb(20.0)
        .pl(21.0)
        .gap(16.0)
        .items_stretch()
        .child(empty_state_header(title, copy, vctx.look))
        .child(empty_state_path_box(hint_text, vctx))
}

fn empty_state_footer(state: &WallpaperPickerState, card_w: f32, vctx: &ViewCtx<'_>) -> El {
    let font_scale = vctx.look.font_scale().max(1.0);
    let mut buttons = vec![render_empty_button(
        EmptyButtonSpec {
            key: "wp-empty-close",
            label: "Close",
            icon: None,
            primary: false,
            action: WallpaperPickerAction::Escape,
        },
        vctx,
    )];
    if state.can_open_folder {
        buttons.push(render_empty_button(
            EmptyButtonSpec {
                key: "wp-empty-open-folder",
                label: "Open Folder",
                icon: Some(IconName::FolderOpen),
                primary: !state.can_choose_image,
                action: WallpaperPickerAction::OpenFolder,
            },
            vctx,
        ));
    }
    if state.can_choose_image {
        buttons.push(render_empty_button(
            EmptyButtonSpec {
                key: "wp-empty-choose",
                label: "Choose Image",
                icon: Some(IconName::ImagePlus),
                primary: true,
                action: WallpaperPickerAction::ChooseImage,
            },
            vctx,
        ));
    }
    let min_row_w = match buttons.len() {
        3 => 390.0,
        2 => 250.0,
        _ => 110.0,
    } * font_scale
        + 44.0;
    let footer_r = (resolve_radius(vctx.corner_radius, 12.0) - 1.0).max(0.0);
    let mut footer = if card_w >= min_row_w {
        row().justify_end().items_center()
    } else {
        col().items_end()
    }
    .key("wp-empty-actions")
    .fill(vctx.look.bg_bar)
    .corners([0.0, 0.0, footer_r, footer_r])
    .pt(14.0)
    .pr(21.0)
    .pb(13.0)
    .pl(21.0)
    .gap(8.0);
    for btn in buttons {
        footer = footer.child(btn);
    }
    footer
}

fn render_empty_state(state: &WallpaperPickerState, vctx: &ViewCtx<'_>, mon_w: f32) -> El {
    let font_scale = vctx.look.font_scale().max(1.0);
    let max_card_w = (mon_w * 0.94).floor();
    let card_w = (440.0 * font_scale).round().min(max_card_w);
    let card = col()
        .key("wp-empty-state")
        .w(card_w)
        .max_w(max_card_w)
        .padding(1.0)
        .items_stretch()
        .fill(vctx.look.bg_base)
        .border(1.0, vctx.look.text_muted)
        .radius(resolve_radius(vctx.corner_radius, 12.0))
        .child(empty_state_body(state, vctx))
        .child(
            el().key("wp-empty-divider")
                .h(1.0)
                .w_full()
                .fill(vctx.look.border_base),
        )
        .child(empty_state_footer(state, card_w, vctx));
    apply_panel_surface_effects(card, vctx.look)
}

fn build_carousel_stage(state: &WallpaperPickerState, metrics: &Metrics, vctx: &ViewCtx<'_>) -> El {
    let total = state.wallpapers.len();
    let selected = state.selected.min(total - 1);
    let fade = 96.0_f32.min(((metrics.stage_w - metrics.hero_w) * 0.5).floor().max(0.0));
    let wheel_dispatch = Arc::clone(&vctx.dispatch);
    let drag_dispatch = Arc::clone(&vctx.dispatch);
    let mut stage = el()
        .key("wp-carousel-stage")
        .size(metrics.stage_w, metrics.stage_h)
        .clip_rounded(0.0)
        .clip_fade(fade, 0.0, fade, 0.0)
        .paint_order(10)
        .on_drag(
            move |host: &mut ComponentHost, drag: &mut rune::Drag, _tx: &mut rune::Tx| {
                let action = match drag.phase {
                    rune::Phase::Down => WallpaperPickerAction::DragDown,
                    rune::Phase::Move => WallpaperPickerAction::DragMove(drag.dx),
                    rune::Phase::Up => WallpaperPickerAction::DragUp { cancelled: false },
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
                wheel_dispatch(WallpaperPickerAction::Wheel(dir), host);
                host.dispatch(ShellAction::RequestRedraw);
                true
            },
        );
    let first = selected.saturating_sub(VISIBLE_RADIUS);
    let last = (selected + VISIBLE_RADIUS).min(total - 1);
    for idx in first..=last {
        let transform = card_transform(idx as isize - selected as isize, metrics);
        let click_dispatch = Arc::clone(&vctx.dispatch);
        stage = stage.child(render_wallpaper_card(
            state,
            idx,
            transform,
            WallpaperCardCtx {
                look: vctx.look,
                image_pool: vctx.image_pool,
                corner_radius: vctx.corner_radius,
                reduce_motion: vctx.reduce_motion,
                is_light: vctx.is_light,
                hero_w: metrics.hero_w,
                hero_h: metrics.hero_h,
                on_click: Box::new(move |host: &mut ComponentHost| {
                    click_dispatch(WallpaperPickerAction::ClickCard(idx), host);
                }),
            },
        ));
    }
    stage
}

pub(super) fn render_wallpaper_picker(vctx: &ViewCtx<'_>) -> El {
    let state = vctx
        .state_ref
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let mon_w = positive_or(vctx.output_size.0, 1920.0);
    let total = state.wallpapers.len();
    if total == 0 {
        return render_empty_state(&state, vctx, mon_w);
    }
    const CONTROLS_ROW_H: f32 = 40.0;
    let has_stacked_actions = mon_w < 600.0 && (state.can_choose_image || state.can_open_folder);
    let mode_extra_h = RAIL_GAP
        + CONTROLS_ROW_H
        + output_strip_extra_height(output_strip_kind(&state))
        + if has_stacked_actions {
            CONTROLS_ROW_H + 6.0
        } else {
            0.0
        };
    let metrics = compute_metrics(vctx.output_size, total > 1, mode_extra_h);
    if let Ok(mut guard) = vctx.state_ref.lock() {
        guard.last_hero_w = metrics.hero_w;
    }
    let stage = build_carousel_stage(&state, &metrics, vctx);
    let stage_slot = if state.diffuse_backdrop {
        el().key("wp-carousel-stage-wrap")
            .size(metrics.stage_w, metrics.stage_h)
            .child(render_diffuse_backdrop(DiffuseBackdropSpec {
                key: "wp-carousel-diffuse-backdrop",
                hero_w: metrics.hero_w,
                hero_h: metrics.hero_h,
                stage_w: metrics.stage_w,
                inset: metrics.inset,
                is_light: vctx.is_light,
            }))
            .child(stage)
    } else {
        stage
    };
    let mut root = col()
        .key("wp-picker-root")
        .center()
        .gap(RAIL_GAP)
        .child(stage_slot);
    if let Some(rail) =
        render_dot_rail(&state, state.selected.min(total - 1), metrics.stage_w, vctx)
    {
        root = root.child(rail);
    }
    root.child(render_mode_controls(&state, vctx, mon_w))
}
