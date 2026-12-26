// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use crate::geometry::{DecorationStyle, Rect, Size, WindowId, WindowPose};
use crate::layout_contract::{LayoutEffects, LayoutEvent, LayoutValue};
use crate::overview::{OverviewLayout, OverviewLayoutInput};
use crate::state::FLOATING_BASE_Z;
use crate::{FLOATING_LAYOUT_ID, MAX_MASTER_RATIO, MIN_MASTER_RATIO};

#[derive(Debug, Clone, PartialEq)]
pub struct LayoutWindow {
    pub id: WindowId,
    pub order: usize,
    pub focused: bool,
    pub weight: f32,
    pub committed_size: Size,
    pub app_id: String,
    pub title: String,
    pub floating: bool,
    pub fullscreen: bool,
    pub floating_rect: Option<Rect>,
    pub min_width: i32,
    pub min_height: i32,
    pub max_width: i32,
    pub max_height: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkspaceSummary {
    pub id: u32,
    pub window_count: usize,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LayoutInput {
    pub workspace: u32,
    pub layout_id: String,
    pub output_size: Size,
    pub top_inset: i32,
    pub outer_gap: i32,
    pub inner_gap: i32,
    pub master_ratio: f32,
    pub focused: Option<WindowId>,
    pub windows: Vec<LayoutWindow>,
}

pub type LayoutOutput = BTreeMap<WindowId, WindowPose>;

pub trait LayoutEngine {
    fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String>;

    fn on_event(
        &mut self,
        _workspace: u32,
        _event: &LayoutEvent,
        _input: &LayoutInput,
    ) -> Result<LayoutEffects, String> {
        Ok(LayoutEffects::default())
    }

    fn on_command(
        &mut self,
        _workspace: u32,
        _command: &str,
        _args: &BTreeMap<String, LayoutValue>,
        _input: &LayoutInput,
    ) -> Result<LayoutEffects, String> {
        Ok(LayoutEffects::default())
    }

    fn overview_order(&mut self, _workspace: u32, _input: &LayoutInput) -> Option<Vec<WindowId>> {
        None
    }

    fn compute_overview(
        &mut self,
        _workspace: u32,
        _input: &OverviewLayoutInput,
    ) -> Result<Option<OverviewLayout>, String> {
        Ok(None)
    }

    fn drop_workspace_state(&mut self, _workspace: u32) {}
}

#[derive(Debug, Default, Clone, Copy)]
pub struct MasterFallbackLayout;

#[derive(Debug, Clone, Copy)]
struct UsableArea {
    outer: i32,
    inner: i32,
    origin_y: i32,
    width: i32,
    height: i32,
}

impl UsableArea {
    fn from_input(input: &LayoutInput) -> Self {
        let top_inset = input.top_inset.max(0);
        let outer = input.outer_gap.max(0);
        let inner = input.inner_gap.max(0);
        Self {
            outer,
            inner,
            origin_y: top_inset + outer,
            width: (input.output_size.width - outer * 2).max(1),
            height: (input.output_size.height - top_inset - outer * 2).max(1),
        }
    }
}

impl LayoutEngine for MasterFallbackLayout {
    fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
        let mut poses = LayoutOutput::new();
        if input.windows.is_empty() {
            return Ok(poses);
        }

        let area = UsableArea::from_input(input);
        if input.layout_id == FLOATING_LAYOUT_ID {
            place_floating_workspace(input, area, &mut poses);
            return Ok(poses);
        }

        let tiled: Vec<&LayoutWindow> = input.windows.iter().filter(|w| !w.floating).collect();
        let floating: Vec<&LayoutWindow> = input.windows.iter().filter(|w| w.floating).collect();

        place_tiled_windows(&tiled, input.master_ratio, area, &mut poses);
        place_pinned_floating(&floating, tiled.len(), input, &mut poses);

        Ok(poses)
    }
}

fn place_floating_workspace(input: &LayoutInput, area: UsableArea, poses: &mut LayoutOutput) {
    let count_i32 = i32::try_from(input.windows.len()).unwrap_or(i32::MAX - 64);
    let win_w = ((area.width as f32 * 0.68).round() as i32).clamp(160.min(area.width), area.width);
    let win_h =
        ((area.height as f32 * 0.72).round() as i32).clamp(120.min(area.height), area.height);
    let slack_x = (area.width - win_w).max(0);
    let slack_y = (area.height - win_h).max(0);
    let step = 36_i32;
    let cascade = step.saturating_mul((count_i32 - 1).max(0));
    let base_x = area.outer + (slack_x - slack_x.min(cascade)) / 2;
    let base_y = area.origin_y + (slack_y - slack_y.min(cascade)) / 2;

    for (idx, win) in input.windows.iter().enumerate() {
        let idx_i32 = i32::try_from(idx).unwrap_or(0);
        let offset_idx = idx_i32 % 6;
        let rect = win.floating_rect.unwrap_or_else(|| {
            let x = (base_x + offset_idx * step).clamp(area.outer, area.outer + slack_x);
            let y = (base_y + offset_idx * step).clamp(area.origin_y, area.origin_y + slack_y);
            Rect::new(x as f32, y as f32, win_w as f32, win_h as f32)
        });
        let is_focused = win.focused || input.focused == Some(win.id);
        let z_index = if is_focused {
            count_i32.saturating_add(10)
        } else {
            idx_i32.saturating_add(1)
        };
        poses.insert(
            win.id,
            WindowPose {
                rect,
                z_index,
                decorations: DecorationStyle::FloatingTitlebar,
                hover_focusable: false,
                ..WindowPose::default()
            },
        );
    }
}

#[derive(Debug, Clone, Copy)]
struct StackColumnBounds {
    x: i32,
    width: i32,
    area: UsableArea,
}

fn place_tiled_windows(
    tiled: &[&LayoutWindow],
    master_ratio: f32,
    area: UsableArea,
    poses: &mut LayoutOutput,
) {
    let Some((&master, stack)) = tiled.split_first() else {
        return;
    };
    if stack.is_empty() {
        let rect = Rect::new(
            area.outer as f32,
            area.origin_y as f32,
            area.width as f32,
            area.height as f32,
        );
        poses.insert(master.id, tiled_pose(rect, 0));
        return;
    }

    let avail_w = (area.width - area.inner).max(2);
    let master_w = compute_master_width(master, stack, master_ratio, avail_w);
    let stack_w = (avail_w - master_w).max(1);
    let stack_x = area.outer + master_w + area.inner;

    let master_rect = Rect::new(
        area.outer as f32,
        area.origin_y as f32,
        master_w as f32,
        area.height as f32,
    );
    poses.insert(master.id, tiled_pose(master_rect, 0));
    let column = StackColumnBounds {
        x: stack_x,
        width: stack_w,
        area,
    };
    place_stack_column(stack, column, poses);
}

fn compute_master_width(
    master: &LayoutWindow,
    stack: &[&LayoutWindow],
    master_ratio: f32,
    avail_w: i32,
) -> i32 {
    let ratio = master_ratio.clamp(MIN_MASTER_RATIO, MAX_MASTER_RATIO);
    let master_w = ((avail_w as f32 * ratio).round() as i32).clamp(1, avail_w - 1);
    let master_min_w = master.min_width.max(0);
    let stack_min_w = stack.iter().map(|w| w.min_width.max(0)).max().unwrap_or(0);
    if master_min_w == 0 && stack_min_w == 0 {
        return master_w;
    }

    let ratio_lo_w = ((avail_w as f32 * MIN_MASTER_RATIO).round() as i32).clamp(1, avail_w - 1);
    let ratio_hi_w =
        ((avail_w as f32 * MAX_MASTER_RATIO).round() as i32).clamp(ratio_lo_w, avail_w - 1);
    let lo_w = master_min_w.max(ratio_lo_w).clamp(ratio_lo_w, ratio_hi_w);
    let hi_w = (avail_w - stack_min_w)
        .min(ratio_hi_w)
        .clamp(ratio_lo_w, ratio_hi_w);
    if lo_w <= hi_w {
        master_w.clamp(lo_w, hi_w)
    } else {
        master_w
    }
}

fn place_stack_column(
    stack: &[&LayoutWindow],
    column: StackColumnBounds,
    poses: &mut LayoutOutput,
) {
    let area = column.area;
    let stack_count = stack.len();
    let stack_count_i32 = i32::try_from(stack_count).unwrap_or(i32::MAX);
    let total_inner = area.inner.saturating_mul(stack_count_i32.saturating_sub(1));
    let avail_h = (area.height - total_inner).max(stack_count_i32);
    let total_weight: f32 = stack
        .iter()
        .map(|w| w.weight.max(0.1))
        .sum::<f32>()
        .max(0.1);

    let mut cur_y = area.origin_y;
    for (idx, win) in stack.iter().enumerate() {
        let idx_i32 = i32::try_from(idx).unwrap_or(0);
        let h = if idx + 1 == stack_count {
            (area.origin_y + area.height - cur_y).max(1)
        } else {
            let frac = win.weight.max(0.1) / total_weight;
            ((avail_h as f32 * frac).round() as i32).max(1)
        };
        let rect = Rect::new(column.x as f32, cur_y as f32, column.width as f32, h as f32);
        poses.insert(win.id, tiled_pose(rect, idx_i32.saturating_add(1)));
        cur_y = cur_y.saturating_add(h).saturating_add(area.inner);
    }
}

fn place_pinned_floating(
    floating: &[&LayoutWindow],
    tiled_count: usize,
    input: &LayoutInput,
    poses: &mut LayoutOutput,
) {
    let area = UsableArea::from_input(input);
    let tiled_count_i32 = i32::try_from(tiled_count).unwrap_or(0);
    let float_count_i32 = i32::try_from(floating.len()).unwrap_or(0);
    let float_base_z = FLOATING_BASE_Z.max(tiled_count_i32.saturating_add(10));
    let default_fw =
        ((area.width as f32 * 0.65).round() as i32).clamp(160.min(area.width), area.width);
    let default_fh =
        ((area.height as f32 * 0.68).round() as i32).clamp(120.min(area.height), area.height);
    let default_rect = Rect::new(
        (area.outer + (area.width - default_fw) / 2) as f32,
        (area.origin_y + (area.height - default_fh) / 2) as f32,
        default_fw as f32,
        default_fh as f32,
    );

    for (idx, win) in floating.iter().enumerate() {
        let idx_i32 = i32::try_from(idx).unwrap_or(0);
        let rect = win.floating_rect.unwrap_or(default_rect);
        let is_focused = win.focused || input.focused == Some(win.id);
        let z_index = if is_focused {
            float_base_z
                .saturating_add(float_count_i32)
                .saturating_add(10)
        } else {
            float_base_z.saturating_add(idx_i32)
        };
        poses.insert(
            win.id,
            WindowPose {
                rect,
                z_index,
                decorations: DecorationStyle::TilingBorder,
                hover_focusable: true,
                ..WindowPose::default()
            },
        );
    }
}

fn tiled_pose(rect: Rect, z_index: i32) -> WindowPose {
    WindowPose {
        rect,
        z_index,
        decorations: DecorationStyle::TilingBorder,
        hover_focusable: true,
        ..WindowPose::default()
    }
}
