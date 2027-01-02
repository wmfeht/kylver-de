// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};

use crate::action::KeyModifiers;
use crate::effect::Effect;
use crate::geometry::{Rect, Size, WindowChrome, WindowId, WindowPose};
use crate::layout_contract::{GesturePhase, LayoutEffects, LayoutEvent, LayoutValue};
use crate::layout_engine::{LayoutEngine, LayoutOutput, LayoutWindow, MasterFallbackLayout};
use crate::output::{OutputId, OutputInsets, WorkspaceKey};
use crate::overview::{GlobalOverviewLayoutInput, compute_global_overview_layout};
use crate::state::{
    ActiveGrab, CompositorState, FLOATING_BASE_Z, FULLSCREEN_INACTIVE_Z, FULLSCREEN_Z,
    MAXIMIZED_TILED_Z, WindowState,
};

use super::ctx::ReduceCtx;
use super::{focus, grab, overview, window_modes, workspace, workspace_move};

pub(crate) fn handle_layout_command(
    ctx: &mut ReduceCtx<'_, '_>,
    target_output: Option<OutputId>,
    command: &str,
    args: &BTreeMap<String, LayoutValue>,
) {
    let key = match target_output {
        Some(output) => {
            let Some(out) = ctx
                .state
                .outputs
                .get(&output)
                .filter(|o| o.is_independent())
            else {
                return;
            };
            WorkspaceKey::new(output, out.active_workspace)
        }
        None => ctx.state.focused_workspace_key(),
    };
    let maybe_fx = if let Some(engine) = ctx.layout.as_deref_mut() {
        let input = ctx.state.layout_input_for_key(key);
        engine
            .on_command(key.engine_id(), command, args, &input)
            .ok()
    } else {
        None
    };
    if let Some(fx) = maybe_fx {
        let should_relayout = fx.handled;
        apply_layout_effects(ctx, key, fx, false);
        ctx.layout_dirty |= should_relayout;
    }
}

pub(crate) fn handle_layout_gesture(
    ctx: &mut ReduceCtx<'_, '_>,
    event: LayoutEvent,
    phase: GesturePhase,
) {
    let key = ctx.state.focused_workspace_key();
    let _ = dispatch_layout_event_for_key(ctx, key, &event);
    if matches!(phase, GesturePhase::End | GesturePhase::Cancel) {
        ctx.state.snap_tiled_springs = false;
    }
}

pub(crate) fn handle_layout_scroll_axis(
    ctx: &mut ReduceCtx<'_, '_>,
    dx: f32,
    dy: f32,
    modifiers: KeyModifiers,
) {
    let key = ctx.state.focused_workspace_key();
    let _ = dispatch_layout_event_for_key(ctx, key, &LayoutEvent::ScrollAxis { dx, dy, modifiers });
}

pub(crate) fn dispatch_layout_event(
    ctx: &mut ReduceCtx<'_, '_>,
    workspace_id: u32,
    event: &LayoutEvent,
) -> bool {
    dispatch_layout_event_for_key(
        ctx,
        WorkspaceKey::new(ctx.state.focused_output, workspace_id),
        event,
    )
}

pub(crate) fn dispatch_layout_event_for_key(
    ctx: &mut ReduceCtx<'_, '_>,
    key: WorkspaceKey,
    event: &LayoutEvent,
) -> bool {
    let maybe_fx = if let Some(engine) = ctx.layout.as_deref_mut() {
        let input = ctx.state.layout_input_for_key(key);
        engine.on_event(key.engine_id(), event, &input).ok()
    } else {
        None
    };
    let Some(fx) = maybe_fx else {
        return false;
    };
    let is_drag_event = matches!(
        event,
        LayoutEvent::DragBegin { .. }
            | LayoutEvent::DragUpdate { .. }
            | LayoutEvent::DragEnd { .. }
    );
    let handled = fx.handled;
    apply_layout_effects(ctx, key, fx, is_drag_event);
    handled
}

fn apply_layout_effects(
    ctx: &mut ReduceCtx<'_, '_>,
    key: WorkspaceKey,
    fx: LayoutEffects,
    is_drag_event: bool,
) {
    if ctx.state.is_locked() {
        ctx.layout_dirty |= fx.handled;
        return;
    }
    apply_layout_drag_flags(ctx, key, &fx, is_drag_event);
    for close_id in fx.close {
        if ctx.state.windows.contains_key(&close_id) {
            ctx.effects.push(Effect::CloseWindow { id: close_id });
        }
    }
    if let Some(float_id) = fx.toggle_floating {
        apply_effect_toggle_floating(ctx, float_id);
    }
    if let Some((fs_id, fullscreen)) = fx.set_fullscreen {
        apply_effect_set_fullscreen(ctx, fs_id, fullscreen);
    }
    if let Some(mv) = fx.move_to_workspace {
        let target_ws = mv.target.resolve(key.index);
        let target_key = WorkspaceKey::new(key.output, target_ws);
        let source_layout_id = ctx.state.workspace_layout_id_for_key(key).to_owned();
        let meta = mv.metadata.as_ref().map(|m| (source_layout_id.as_str(), m));
        workspace_move::move_windows_to_key_internal(ctx, &mv.windows, target_key, meta);
    }
    if let Some(target) = fx.switch_workspace {
        let target_ws = target.resolve(key.index);
        workspace::switch_workspace_on_output_internal(ctx, key.output, target_ws);
    }
    apply_effect_focus(ctx.state, fx.focus);
}

fn apply_layout_drag_flags(
    ctx: &mut ReduceCtx<'_, '_>,
    key: WorkspaceKey,
    fx: &LayoutEffects,
    is_drag_event: bool,
) {
    if fx.handled || fx.snap_springs {
        ctx.state.snap_tiled_springs = fx.snap_springs;
    }
    let update_preview = fx.drop_preview.is_some() || (is_drag_event && fx.handled);
    if update_preview {
        let (ox, oy) = ctx.state.output_layout_origin_for_output(key.output);
        ctx.state.drop_preview = fx.drop_preview.map(|mut r| {
            r.x += ox;
            r.y += oy;
            r
        });
    }
    ctx.layout_dirty |= fx.handled;
}

fn apply_effect_toggle_floating(ctx: &mut ReduceCtx<'_, '_>, float_id: WindowId) {
    let Some((key, is_floating)) = window_modes::toggle_window_floating(ctx.state, float_id) else {
        return;
    };
    if let Some(engine) = ctx.layout.as_deref_mut() {
        let input = ctx.state.layout_input_for_key(key);
        let _ = engine.on_event(
            key.engine_id(),
            &LayoutEvent::WindowFloatingChanged {
                id: float_id,
                floating: is_floating,
            },
            &input,
        );
    }
    if !ctx.state.is_workspace_key_visible(key) {
        return;
    }
    let should_clear_obstructing =
        !is_floating && ctx.state.focused == Some(float_id) && !ctx.state.overview.active;
    if should_clear_obstructing && !ctx.state.is_locked() {
        let _ = focus::exit_obstructing_visibility_for_focus(ctx.state, float_id);
    }
    ctx.layout_dirty = true;
}

fn apply_effect_set_fullscreen(ctx: &mut ReduceCtx<'_, '_>, fs_id: WindowId, fullscreen: bool) {
    let Some(key) = ctx
        .state
        .windows
        .get_mut(&fs_id)
        .filter(|w| !w.is_hidden() && w.fullscreen != fullscreen)
        .map(|w| {
            w.fullscreen = fullscreen;
            w.workspace_key()
        })
    else {
        return;
    };
    ctx.state.return_home_bookmarks.remove(&fs_id);
    if fullscreen {
        ctx.state.last_fullscreen_focus.insert(key, fs_id);
        grab::clear_grab_references_for_window(ctx.state, fs_id);
    } else if ctx.state.last_fullscreen_focus.get(&key) == Some(&fs_id) {
        ctx.state.last_fullscreen_focus.remove(&key);
    }
    if key != ctx.state.focused_workspace_key() || ctx.state.overview.active {
        return;
    }
    if fullscreen {
        ctx.state.focused = Some(fs_id);
    } else if ctx.state.focused == Some(fs_id) {
        let _ = focus::exit_obstructing_visibility_for_focus(ctx.state, fs_id);
    }
    ctx.layout_dirty = true;
}

fn apply_effect_focus(state: &mut CompositorState, focus_id: Option<WindowId>) {
    let Some(focus_id) = focus_id else {
        return;
    };
    let focused_key = state.focused_workspace_key();
    let valid = state
        .windows
        .get(&focus_id)
        .is_some_and(|w| !w.is_hidden() && w.workspace_key() == focused_key);
    if valid {
        state.focused = Some(focus_id);
    }
}

pub(crate) fn cycle_output_workspace_layout(state: &mut CompositorState, output: OutputId) -> bool {
    let total = state.available_layouts.len();
    if total == 0 {
        return false;
    }
    let active_ws = state
        .outputs
        .get(&output)
        .map_or(state.active_workspace, |o| o.active_workspace)
        .max(1);
    let key = WorkspaceKey::new(output, active_ws);
    let current = state.workspace_layout_id_for_key(key).to_owned();
    let start_idx = state
        .available_layouts
        .iter()
        .position(|id| id == &current)
        .unwrap_or(0);
    for offset in 1..=total {
        let candidate = &state.available_layouts[(start_idx + offset) % total];
        if !state.is_layout_disabled(candidate) && candidate != &current {
            state.workspace_layouts.insert(key, candidate.clone());
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, Copy)]
struct WorkspaceLayoutTarget {
    key: WorkspaceKey,
    out_rect: Rect,
    insets: OutputInsets,
}

#[derive(Debug, Clone, Copy)]
struct PreviewSwap {
    key: WorkspaceKey,
    a: WindowId,
    b: WindowId,
}

pub(crate) fn apply_layout(
    state: &mut CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
) {
    if state.overview.active {
        apply_overview_layout(state, layout);
        return;
    }
    let targets = collect_visible_layout_targets(state);
    let active_tiled_move_ws = active_tiled_move_workspace(state);
    let preview_swap = active_preview_swap(state);

    for target in targets {
        apply_workspace_layout(state, layout, target, (active_tiled_move_ws, preview_swap));
    }
}

fn apply_overview_layout(state: &mut CompositorState, layout: &mut Option<&mut dyn LayoutEngine>) {
    let sections = overview::collect_global_overview_sections(state, layout);
    let (all_items, sizes) = index_overview_section_windows(&sections);
    state.overview.all_items = all_items;

    let output_count = state
        .outputs
        .values()
        .filter(|out| out.is_independent())
        .count()
        .max(1);
    let preview_workspace = (state.overview.workspace != state.overview.origin_workspace)
        .then_some(state.overview.workspace);
    let insets = state.effective_overview_insets(state.focused_output);
    let (output_size, origin) = overview_usable_output_and_origin(state, insets);
    let ov = compute_global_overview_layout(&GlobalOverviewLayoutInput {
        sections,
        app_catalog: &state.app_catalog,
        filter_query: &state.overview.filter_query,
        stash_only: state.overview.stash_only,
        selected: state.overview.selected_item.as_ref(),
        hovered: state.overview.hovered_item.as_ref(),
        output_size,
        top_inset: insets.top,
        output_count,
        origin_workspace: state.overview.origin_workspace,
        preview_workspace,
        camera_x: state.overview.camera_x,
        camera_y: state.overview.camera_y,
        manual_pan: state.overview.manual_pan,
        manual_scroll: state.overview.manual_scroll,
        cell_size: state.overview.cell_size,
        card_gap: state.overview.card_gap,
        label_height: state.overview.label_height,
        label_gap: state.overview.label_gap,
        max_ghost_cards: state.overview.max_ghost_cards,
    });

    commit_overview_geometry(state, ov, origin);
    apply_overview_dismissed_poses(state, &sizes);
}

fn overview_usable_output_and_origin(
    state: &CompositorState,
    insets: OutputInsets,
) -> (Size, (f32, f32)) {
    let (base_origin, out_size) = state.focused_output_state().map_or_else(
        || ((0.0, 0.0), state.output_size),
        |out| ((out.logical_rect.x, out.logical_rect.y), out.logical_size()),
    );
    let width = (i64::from(out_size.width) - i64::from(insets.left) - i64::from(insets.right))
        .clamp(1, i64::from(i32::MAX)) as i32;
    let height = (i64::from(out_size.height) - i64::from(insets.bottom))
        .clamp(1, i64::from(i32::MAX)) as i32;
    let origin = (base_origin.0 + insets.left as f32, base_origin.1);
    (Size::new(width, height), origin)
}

fn index_overview_section_windows(
    sections: &[crate::overview::GlobalOverviewSectionInput],
) -> (Vec<WindowId>, BTreeMap<WindowId, (f32, f32)>) {
    let mut all_items = Vec::new();
    let mut sizes = BTreeMap::new();
    for sec in sections {
        for win in &sec.windows {
            if !all_items.contains(&win.id) {
                all_items.push(win.id);
            }
            sizes.insert(win.id, (win.width, win.height));
        }
    }
    (all_items, sizes)
}

fn commit_overview_geometry(
    state: &mut CompositorState,
    ov: crate::overview::GlobalOverviewLayout,
    origin: (f32, f32),
) {
    state.overview.camera_x = ov.camera_x;
    state.overview.camera_y = ov.camera_y;
    state.overview.filtered_items = ov.filtered_items;
    state.overview.sync_window_mirrors();
    state.overview.sections = translate_overview_sections(ov.sections, origin);
    state.overview.cards = translate_overview_cards(ov.cards, origin);
    save_and_apply_overview_poses(state, ov.poses, origin);
}

fn translate_overview_sections(
    sections: Vec<crate::overview::OverviewSectionHeaderGeometry>,
    origin: (f32, f32),
) -> Vec<crate::overview::OverviewSectionHeaderGeometry> {
    sections
        .into_iter()
        .map(|mut sec| {
            sec.rect.x += origin.0;
            sec.rect.y += origin.1;
            sec
        })
        .collect()
}

fn translate_overview_cards(
    cards: Vec<crate::overview::OverviewCardGeometry>,
    origin: (f32, f32),
) -> Vec<crate::overview::OverviewCardGeometry> {
    cards
        .into_iter()
        .map(|mut card| {
            card.cell_rect.x += origin.0;
            card.cell_rect.y += origin.1;
            card.visual_rect.x += origin.0;
            card.visual_rect.y += origin.1;
            card.label_rect.x += origin.0;
            card.label_rect.y += origin.1;
            card
        })
        .collect()
}

fn save_and_apply_overview_poses(
    state: &mut CompositorState,
    poses: BTreeMap<WindowId, WindowPose>,
    origin: (f32, f32),
) {
    for (id, mut pose) in poses {
        pose.rect.x += origin.0;
        pose.rect.y += origin.1;
        if let Some(win) = state.windows.get_mut(&id) {
            state
                .overview_saved_poses
                .entry(id)
                .or_insert_with(|| win.desired_pose.clone());
            state
                .overview_saved_decorations
                .entry(id)
                .or_insert(win.desired_pose.chrome);
            win.desired_pose = pose;
        }
    }
}

fn apply_overview_dismissed_poses(
    state: &mut CompositorState,
    sizes: &BTreeMap<WindowId, (f32, f32)>,
) {
    let all_items = state.overview.all_items.clone();
    for id in all_items {
        if state.overview.items.contains(&id) {
            continue;
        }
        let Some(win) = state.windows.get_mut(&id) else {
            continue;
        };
        state
            .overview_saved_poses
            .entry(id)
            .or_insert_with(|| win.desired_pose.clone());
        let fallback = (
            win.desired_pose.rect.width.max(1.0),
            win.desired_pose.rect.height.max(1.0),
        );
        let (orig_w, orig_h) = sizes.get(&id).copied().unwrap_or(fallback);
        let already_dismissed = win.desired_pose.opacity == 0.0 && win.desired_pose.z_index == -10;
        let dismissed_scale = if already_dismissed {
            win.desired_pose.scale.clamp(0.08, 1.0)
        } else {
            (win.desired_pose.scale * 0.88).max(0.08)
        };
        win.desired_pose.rect.width = orig_w.max(1.0);
        win.desired_pose.rect.height = orig_h.max(1.0);
        win.desired_pose.opacity = 0.0;
        win.desired_pose.scale = dismissed_scale;
        win.desired_pose.z_index = -10;
        win.desired_pose.hidden = false;
        win.desired_pose.hover_focusable = false;
        win.desired_pose.tab_strip = None;
    }
}

fn collect_visible_layout_targets(state: &CompositorState) -> Vec<WorkspaceLayoutTarget> {
    if state.outputs.is_empty() {
        return vec![WorkspaceLayoutTarget {
            key: state.focused_workspace_key(),
            out_rect: Rect::new(
                0.0,
                0.0,
                state.output_size.width.max(1) as f32,
                state.output_size.height.max(1) as f32,
            ),
            insets: OutputInsets::new(state.top_inset, 0, 0, 0),
        }];
    }
    state
        .outputs
        .values()
        .filter(|out| out.is_independent())
        .map(|out| WorkspaceLayoutTarget {
            key: WorkspaceKey::new(out.id, out.active_workspace),
            out_rect: out.logical_rect,
            insets: out.insets.clamped(),
        })
        .collect()
}

fn active_tiled_move_workspace(state: &CompositorState) -> Option<WorkspaceKey> {
    let Some(ActiveGrab::Move {
        window,
        was_floating: false,
        ..
    }) = &state.active_grab
    else {
        return None;
    };
    state
        .windows
        .get(window)
        .filter(|w| !w.is_hidden() && !w.floating)
        .map(WindowState::workspace_key)
}

fn active_preview_swap(state: &CompositorState) -> Option<PreviewSwap> {
    if state.drag_plugin_handled {
        return None;
    }
    let Some(ActiveGrab::Move {
        window,
        hovered_target: Some(target),
        was_floating: false,
        origin_output,
        hovered_output,
        ..
    }) = &state.active_grab
    else {
        return None;
    };
    if hovered_output.unwrap_or(*origin_output) != *origin_output || *window == *target {
        return None;
    }
    let w = state.windows.get(window)?;
    let t = state.windows.get(target)?;
    is_valid_preview_swap_pair(w, t).then_some(PreviewSwap {
        key: w.workspace_key(),
        a: *window,
        b: *target,
    })
}

fn is_valid_preview_swap_pair(w: &WindowState, t: &WindowState) -> bool {
    let w_tiled = !w.is_hidden() && !w.floating;
    let t_tiled = !t.is_hidden() && !t.floating;
    w_tiled && t_tiled && w.workspace_key() == t.workspace_key()
}

fn apply_workspace_layout(
    state: &mut CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
    target: WorkspaceLayoutTarget,
    move_ctx: (Option<WorkspaceKey>, Option<PreviewSwap>),
) {
    let key = target.key;
    let (active_tiled_move_key, preview_swap) = move_ctx;
    let mut input = state.layout_input_for_key(key);
    let is_preview_ws = preview_swap
        .filter(|p| p.key == key)
        .is_some_and(|p| swap_layout_input_windows(&mut input.windows, p.a, p.b));
    let preserve_tiled_rect = is_preview_ws || active_tiled_move_key == Some(key);
    let plugin_poses = layout
        .as_deref_mut()
        .and_then(|engine| engine.compute(&input).ok());
    let save_bounds = plugin_poses.is_some() && !state.drag_plugin_handled;
    let computed_poses =
        plugin_poses.unwrap_or_else(|| MasterFallbackLayout.compute(&input).unwrap_or_default());

    let usable_rect = compute_usable_rect(target);
    let offset = (
        target.out_rect.x + target.insets.left as f32,
        target.out_rect.y,
    );
    let is_floating_ws = state.is_workspace_key_floating_layout(key);
    let handled_floating = apply_computed_poses(
        state,
        computed_poses,
        (key, offset, usable_rect),
        (
            FloatingPoseMode::new(is_floating_ws, save_bounds),
            preserve_tiled_rect,
        ),
    );
    apply_fallback_floating_poses(state, key, (usable_rect, is_floating_ws), &handled_floating);
    apply_fullscreen_poses(state, key, target.out_rect);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FloatingPoseMode {
    TiledWorkspace,
    Temporary,
    Persist,
}

impl FloatingPoseMode {
    const fn new(floating: bool, save_bounds: bool) -> Self {
        match (floating, save_bounds) {
            (false, _) => Self::TiledWorkspace,
            (true, false) => Self::Temporary,
            (true, true) => Self::Persist,
        }
    }
}

fn compute_usable_rect(target: WorkspaceLayoutTarget) -> Rect {
    let out_w = (target.out_rect.width.round() as i32).max(1);
    let out_h = (target.out_rect.height.round() as i32).max(1);
    Rect::new(
        target.out_rect.x + target.insets.left as f32,
        target.out_rect.y + target.insets.top as f32,
        (out_w - target.insets.left - target.insets.right).max(1) as f32,
        (out_h - target.insets.top - target.insets.bottom).max(1) as f32,
    )
}

fn apply_computed_poses(
    state: &mut CompositorState,
    computed_poses: LayoutOutput,
    geom: (WorkspaceKey, (f32, f32), Rect),
    flags: (FloatingPoseMode, bool),
) -> BTreeSet<WindowId> {
    let (key, (offset_x, offset_y), usable_rect) = geom;
    let (mode, preserve_tiled_rect) = flags;
    let top_maximized_tiled = focus::top_maximized_tiled_on_key(state, key);
    let mut max_tiled_z = MAXIMIZED_TILED_Z;
    let mut handled_floating = BTreeSet::new();

    for (id, mut pose) in computed_poses {
        pose.rect.x += offset_x;
        pose.rect.y += offset_y;
        let Some(win) = state.windows.get_mut(&id) else {
            continue;
        };
        if win.is_hidden() || win.workspace_key() != key {
            continue;
        }
        if win.floating {
            apply_floating_window_pose(win, pose, usable_rect, mode);
            handled_floating.insert(id);
        } else if mode != FloatingPoseMode::TiledWorkspace {
            apply_floating_window_pose(win, pose, usable_rect, mode);
        } else {
            if !preserve_tiled_rect {
                win.tiled_rect = pose.rect;
                state.window_decorations.entry(id).or_default().tiled = Some(pose.chrome_mode());
            }
            let is_top_max = top_maximized_tiled == Some(id);
            apply_tiled_window_pose(win, pose, (usable_rect, is_top_max), &mut max_tiled_z);
        }
    }
    handled_floating
}

const fn resolve_floating_pose_chrome(current: WindowChrome, is_floating_ws: bool) -> WindowChrome {
    if !is_floating_ws && matches!(current, WindowChrome::Titlebar) {
        WindowChrome::None
    } else {
        current
    }
}

fn apply_floating_window_pose(
    win: &mut WindowState,
    mut pose: WindowPose,
    usable_rect: Rect,
    mode: FloatingPoseMode,
) {
    pose.chrome =
        resolve_floating_pose_chrome(pose.chrome, mode != FloatingPoseMode::TiledWorkspace);
    if win.maximized && !win.fullscreen {
        apply_maximized_floating_pose(win, &mut pose, usable_rect, !win.floating);
        win.desired_pose = pose;
        return;
    }
    let collapsed = pose.rect.width <= 1.0 || pose.rect.height <= 1.0;
    if let Some(saved) = win.floating_rect.filter(|_| collapsed) {
        pose.rect = saved;
    }
    // Keep all saved bounds intact until a shared resize or move is committed.
    if mode == FloatingPoseMode::Persist && !win.fullscreen {
        win.floating_rect = Some(pose.rect);
    }
    win.desired_pose = pose;
}

fn apply_maximized_floating_pose(
    win: &mut WindowState,
    pose: &mut WindowPose,
    usable_rect: Rect,
    is_floating_ws_member: bool,
) {
    pose.rect = usable_rect;
    pose.hidden = false;
    pose.scale = 1.0;
    pose.opacity = 1.0;
    pose.rotation = 0.0;
    if is_floating_ws_member {
        pose.hover_focusable = true;
    }
    win.floating_rect = Some(usable_rect);
}

fn apply_tiled_window_pose(
    win: &mut WindowState,
    pose: WindowPose,
    opts: (Rect, bool),
    max_tiled_z: &mut i32,
) {
    let (usable_rect, is_top_max) = opts;
    if win.maximized && !win.fullscreen {
        let z = if is_top_max {
            FLOATING_BASE_Z - 1
        } else {
            let cur = (*max_tiled_z).min(FLOATING_BASE_Z - 2);
            *max_tiled_z = (*max_tiled_z + 1).min(FLOATING_BASE_Z - 2);
            cur
        };
        win.desired_pose = WindowPose {
            rect: usable_rect,
            z_index: z,
            chrome: WindowChrome::None,
            ..WindowPose::default()
        };
    } else {
        win.desired_pose = pose;
    }
}

fn apply_fallback_floating_poses(
    state: &mut CompositorState,
    key: WorkspaceKey,
    geom: (Rect, bool),
    handled_floating: &BTreeSet<WindowId>,
) {
    let (usable_rect, is_floating_ws) = geom;
    let mut floating_z = if is_floating_ws { 1 } else { FLOATING_BASE_Z };
    let order = state.order.clone();
    for id in order {
        if handled_floating.contains(&id) {
            continue;
        }
        let is_focused = state.focused == Some(id);
        let Some(win) = state.windows.get_mut(&id) else {
            continue;
        };
        if !is_fallback_floating_candidate(win, key) {
            continue;
        }
        let rect = if win.maximized {
            win.floating_rect = Some(usable_rect);
            usable_rect
        } else {
            win.floating_rect.unwrap_or(win.desired_pose.rect)
        };
        let z = if is_focused {
            floating_z + 50
        } else {
            floating_z
        };
        win.desired_pose = WindowPose {
            rect,
            z_index: z,
            chrome: resolve_floating_pose_chrome(WindowChrome::Titlebar, is_floating_ws),
            hover_focusable: !is_floating_ws,
            ..WindowPose::default()
        };
        floating_z += 1;
    }
}

fn is_fallback_floating_candidate(win: &WindowState, key: WorkspaceKey) -> bool {
    !win.is_hidden() && win.workspace_key() == key && win.floating && !win.fullscreen
}

fn is_fullscreen_on_workspace(win: &WindowState, key: WorkspaceKey) -> bool {
    !win.is_hidden() && win.workspace_key() == key && win.fullscreen
}

fn apply_fullscreen_poses(state: &mut CompositorState, key: WorkspaceKey, out_rect: Rect) {
    let fs_rect = Rect::new(
        out_rect.x,
        out_rect.y,
        out_rect.width.max(1.0),
        out_rect.height.max(1.0),
    );
    let top_fullscreen = focus::top_fullscreen_on_key(state, key);
    let order = state.order.clone();
    for id in order {
        let Some(win) = state.windows.get_mut(&id) else {
            continue;
        };
        if !is_fullscreen_on_workspace(win, key) {
            continue;
        }
        let z_index = if top_fullscreen == Some(id) {
            FULLSCREEN_Z
        } else {
            FULLSCREEN_INACTIVE_Z
        };
        win.desired_pose = WindowPose {
            rect: fs_rect,
            z_index,
            chrome: WindowChrome::None,
            ..WindowPose::default()
        };
    }
}

fn swap_layout_input_windows(windows: &mut [LayoutWindow], a: WindowId, b: WindowId) -> bool {
    let Some(ia) = windows.iter().position(|w| w.id == a) else {
        return false;
    };
    let Some(ib) = windows.iter().position(|w| w.id == b) else {
        return false;
    };
    if ia == ib {
        return false;
    }
    windows.swap(ia, ib);
    windows[ia].order = ia;
    windows[ib].order = ib;
    true
}
