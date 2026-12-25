// SPDX-License-Identifier: MIT

//! Overview selection, 2D grid/section navigation, camera scrolling, and filter query editing.

use crate::geometry::WindowId;
use crate::overview::{
    MAX_OVERVIEW_FILTER_CHARS, OverviewCardGeometry, OverviewDirection, OverviewItemId,
    OverviewSectionKind, OverviewTargetAction,
};
use crate::state::CompositorState;

use super::ctx::ReduceCtx;
use super::{overview, workspace};

pub(crate) fn select_overview_item(
    state: &mut CompositorState,
    item: OverviewItemId,
    update_preferred_col: bool,
) {
    if update_preferred_col {
        state.overview.preferred_col = state
            .overview
            .cards
            .iter()
            .find(|c| c.item == item)
            .map(|c| c.col_in_row);
    }
    state.overview.selected_item = Some(item);
    state.overview.manual_pan = false;
    state.overview.manual_scroll = false;
    state.overview.reveal_action = None;
    state.overview.selection_notice = None;
    state.overview.launch_failure = None;
    state.overview.sync_window_mirrors();
}

pub(crate) fn handle_select_delta(ctx: &mut ReduceCtx<'_, '_>, delta: i32) {
    if !ctx.state.overview.active || ctx.state.overview.filtered_items.is_empty() {
        return;
    }
    let len = ctx.state.overview.filtered_items.len();
    let cur = ctx.state.overview.selected_item.as_ref().and_then(|sel| {
        ctx.state
            .overview
            .filtered_items
            .iter()
            .position(|item| item == sel)
    });
    let next = match cur {
        Some(idx) => (idx as i64 + i64::from(delta)).rem_euclid(len as i64) as usize,
        None if delta < 0 => len - 1,
        None => 0,
    };
    let next_item = ctx.state.overview.filtered_items[next].clone();
    select_overview_item(ctx.state, next_item, true);
    ctx.layout_dirty = true;
}

pub(crate) fn handle_move_selection(ctx: &mut ReduceCtx<'_, '_>, direction: OverviewDirection) {
    if ctx.state.overview.active && move_overview_selection_2d(ctx.state, direction) {
        ctx.layout_dirty = true;
    }
}

pub(crate) fn handle_jump_section(ctx: &mut ReduceCtx<'_, '_>, delta: i32) {
    if ctx.state.overview.active && jump_overview_section(ctx.state, delta) {
        ctx.layout_dirty = true;
    }
}

pub(crate) fn handle_select_index(ctx: &mut ReduceCtx<'_, '_>, idx: usize) {
    if !ctx.state.overview.active {
        return;
    }
    if let Some(item) = ctx.state.overview.filtered_items.get(idx).cloned() {
        select_overview_item(ctx.state, item, true);
        ctx.layout_dirty = true;
    }
}

pub(crate) fn handle_select_item(ctx: &mut ReduceCtx<'_, '_>, item: OverviewItemId) {
    if ctx.state.overview.active && ctx.state.overview.filtered_items.contains(&item) {
        select_overview_item(ctx.state, item, true);
        ctx.layout_dirty = true;
    }
}

pub(crate) fn handle_hover_item(ctx: &mut ReduceCtx<'_, '_>, hovered: Option<OverviewItemId>) {
    if !ctx.state.overview.active {
        return;
    }
    let next = hovered.filter(|item| ctx.state.overview.filtered_items.contains(item));
    if ctx.state.overview.hovered_item != next {
        ctx.state.overview.hovered_item = next;
        ctx.state.overview.sync_window_mirrors();
        ctx.layout_dirty = true;
    }
}

pub(crate) fn handle_hover_window(ctx: &mut ReduceCtx<'_, '_>, hovered: Option<WindowId>) {
    handle_hover_item(ctx, hovered.map(OverviewItemId::Window));
}

pub(crate) fn reveal_selected_overview_item(
    ctx: &mut ReduceCtx<'_, '_>,
    action: OverviewTargetAction,
) {
    if !ctx.state.overview.active {
        return;
    }
    if !matches!(
        ctx.state.overview.selected_item,
        Some(OverviewItemId::Window(_))
    ) {
        return;
    }
    ctx.state.overview.manual_pan = false;
    ctx.state.overview.manual_scroll = false;
    ctx.state.overview.reveal_action = Some(action);
    ctx.layout_dirty = true;
}

pub(crate) fn handle_pan_camera(ctx: &mut ReduceCtx<'_, '_>, dx: f32) {
    if !ctx.state.overview.active || !ctx.state.overview.is_filtered() {
        return;
    }
    if dx.is_finite() {
        ctx.state.overview.camera_x += dx;
        ctx.state.overview.manual_pan = true;
        ctx.state.overview.reveal_action = None;
        ctx.layout_dirty = true;
    }
}

pub(crate) fn handle_scroll_y(ctx: &mut ReduceCtx<'_, '_>, dy: f32) {
    if !ctx.state.overview.active || ctx.state.overview.is_filtered() {
        return;
    }
    if dy.is_finite() {
        ctx.state.overview.camera_y += dy;
        ctx.state.overview.manual_scroll = true;
        ctx.state.overview.reveal_action = None;
        ctx.layout_dirty = true;
    }
}

pub(crate) fn handle_switch_workspace_delta(ctx: &mut ReduceCtx<'_, '_>, delta: i32) {
    if !ctx.state.overview.active {
        return;
    }
    let max_ws = i64::from(ctx.state.max_workspace_id());
    let target_ws = u32::try_from(
        (i64::from(ctx.state.overview.workspace) + i64::from(delta)).clamp(1, max_ws),
    )
    .unwrap_or(1);
    workspace::switch_workspace_internal(ctx, target_ws);
}

fn finish_filter_mutation(ctx: &mut ReduceCtx<'_, '_>) {
    ctx.state.overview.manual_pan = false;
    ctx.state.overview.manual_scroll = false;
    ctx.state.overview.reveal_action = None;
    ctx.state.overview.selection_notice = None;
    overview::apply_overview_filter(ctx.state, ctx.layout, true);
    ctx.layout_dirty = true;
}

fn finish_query_edit(ctx: &mut ReduceCtx<'_, '_>, prev_trimmed: &str) {
    let query_unchanged = prev_trimmed == ctx.state.overview.filter_query.trim();
    if overview::apply_overview_filter_for_query_edit(ctx.state, ctx.layout, query_unchanged) {
        ctx.layout_dirty = true;
    }
}

pub(crate) fn handle_filter_append(ctx: &mut ReduceCtx<'_, '_>, text: String) {
    if !ctx.state.overview.active {
        return;
    }
    let prev_trimmed = ctx.state.overview.filter_query.trim().to_owned();
    let mut count = ctx.state.overview.filter_query.chars().count();
    let mut appended = false;
    for ch in text.chars().filter(|c| !c.is_control()) {
        if ctx.state.overview.filter_query.is_empty() && ch.is_whitespace() {
            continue;
        }
        if count >= MAX_OVERVIEW_FILTER_CHARS {
            break;
        }
        ctx.state.overview.filter_query.push(ch);
        count += 1;
        appended = true;
    }
    if appended {
        finish_query_edit(ctx, &prev_trimmed);
    }
}

pub(crate) fn handle_filter_pop(ctx: &mut ReduceCtx<'_, '_>) {
    if !ctx.state.overview.active {
        return;
    }
    let prev_trimmed = ctx.state.overview.filter_query.trim().to_owned();
    if ctx.state.overview.filter_query.pop().is_some() {
        finish_query_edit(ctx, &prev_trimmed);
    }
}

pub(crate) fn handle_filter_pop_word(ctx: &mut ReduceCtx<'_, '_>) {
    if !ctx.state.overview.active || ctx.state.overview.filter_query.is_empty() {
        return;
    }
    let prev_trimmed = ctx.state.overview.filter_query.trim().to_owned();
    let prev_len = ctx.state.overview.filter_query.len();
    pop_trailing_while(&mut ctx.state.overview.filter_query, char::is_whitespace);
    pop_trailing_while(&mut ctx.state.overview.filter_query, |c| !c.is_whitespace());
    if ctx.state.overview.filter_query.len() != prev_len {
        finish_query_edit(ctx, &prev_trimmed);
    }
}

fn pop_trailing_while(query: &mut String, pred: impl Fn(char) -> bool) {
    while query.chars().next_back().is_some_and(&pred) {
        query.pop();
    }
}

pub(crate) fn handle_filter_clear(ctx: &mut ReduceCtx<'_, '_>) {
    if ctx.state.overview.active && !ctx.state.overview.filter_query.is_empty() {
        ctx.state.overview.filter_query.clear();
        finish_filter_mutation(ctx);
    }
}

pub(crate) fn handle_set_filter(ctx: &mut ReduceCtx<'_, '_>, query: String) {
    if !ctx.state.overview.active {
        return;
    }
    let prev_trimmed = ctx.state.overview.filter_query.trim().to_owned();
    let sanitized: String = query
        .chars()
        .filter(|c| !c.is_control())
        .skip_while(|c| c.is_whitespace())
        .take(MAX_OVERVIEW_FILTER_CHARS)
        .collect();
    if ctx.state.overview.filter_query != sanitized {
        ctx.state.overview.filter_query = sanitized;
        finish_query_edit(ctx, &prev_trimmed);
    }
}

pub(crate) fn handle_toggle_stash_filter(ctx: &mut ReduceCtx<'_, '_>) {
    if ctx.state.overview.active {
        ctx.state.overview.stash_only = !ctx.state.overview.stash_only;
        finish_filter_mutation(ctx);
    }
}

pub(crate) fn handle_set_stash_filter(ctx: &mut ReduceCtx<'_, '_>, enabled: bool) {
    if ctx.state.overview.active && ctx.state.overview.stash_only != enabled {
        ctx.state.overview.stash_only = enabled;
        finish_filter_mutation(ctx);
    }
}

fn find_origin_section_index(state: &CompositorState) -> usize {
    state
        .overview
        .sections
        .iter()
        .position(|s| {
            matches!(
                s.kind,
                OverviewSectionKind::Workspace {
                    is_active: true,
                    ..
                }
            )
        })
        .unwrap_or(0)
}

fn move_overview_selection_2d(state: &mut CompositorState, direction: OverviewDirection) -> bool {
    if state.overview.cards.is_empty() {
        return false;
    }
    let cur_idx = state
        .overview
        .selected_item
        .as_ref()
        .and_then(|sel| state.overview.cards.iter().position(|c| &c.item == sel));

    let Some(cur_idx) = cur_idx else {
        return select_from_unselected_overview(state, direction);
    };
    if state.overview.is_filtered() {
        return move_filtered_selection(state, cur_idx, direction);
    }
    match direction {
        OverviewDirection::Left => select_card_at(state, cur_idx.saturating_sub(1), true),
        OverviewDirection::Right => {
            let max_idx = state.overview.cards.len() - 1;
            select_card_at(state, (cur_idx + 1).min(max_idx), true)
        }
        OverviewDirection::Up | OverviewDirection::Down => {
            move_grid_selection_vertical(state, cur_idx, direction)
        }
    }
}

fn select_card_at(state: &mut CompositorState, idx: usize, update_col: bool) -> bool {
    let next_item = state.overview.cards[idx].item.clone();
    select_overview_item(state, next_item, update_col);
    true
}

fn move_filtered_selection(
    state: &mut CompositorState,
    cur_idx: usize,
    direction: OverviewDirection,
) -> bool {
    let next_idx = match direction {
        OverviewDirection::Left | OverviewDirection::Up => cur_idx.saturating_sub(1),
        OverviewDirection::Right | OverviewDirection::Down => {
            (cur_idx + 1).min(state.overview.cards.len() - 1)
        }
    };
    select_card_at(state, next_idx, true)
}

fn select_from_unselected_overview(
    state: &mut CompositorState,
    direction: OverviewDirection,
) -> bool {
    if state.overview.is_filtered() {
        let target = match direction {
            OverviewDirection::Down | OverviewDirection::Right => state.overview.cards.first(),
            OverviewDirection::Up | OverviewDirection::Left => state.overview.cards.last(),
        };
        return select_optional_card(state, target.map(|c| c.item.clone()), true);
    }

    let origin_sec = find_origin_section_index(state);
    match direction {
        OverviewDirection::Down | OverviewDirection::Right => {
            let item = state
                .overview
                .cards
                .iter()
                .find(|c| c.section_idx > origin_sec)
                .or_else(|| state.overview.cards.first())
                .map(|c| c.item.clone());
            select_optional_card(state, item, true)
        }
        OverviewDirection::Up | OverviewDirection::Left => {
            let item = pick_card_above_origin(state, origin_sec, direction);
            select_optional_card(state, item, direction == OverviewDirection::Left)
        }
    }
}

fn select_optional_card(
    state: &mut CompositorState,
    item: Option<OverviewItemId>,
    update_col: bool,
) -> bool {
    let Some(item) = item else {
        return false;
    };
    select_overview_item(state, item, update_col);
    true
}

fn pick_card_above_origin(
    state: &CompositorState,
    origin_sec: usize,
    direction: OverviewDirection,
) -> Option<OverviewItemId> {
    let prev_sec = state
        .overview
        .cards
        .iter()
        .rev()
        .find(|c| c.section_idx < origin_sec)
        .map(|c| c.section_idx);
    let Some(sec) = prev_sec else {
        return state.overview.cards.last().map(|c| c.item.clone());
    };
    let last_row = state
        .overview
        .cards
        .iter()
        .filter(|c| c.section_idx == sec)
        .map(|c| c.row_in_section)
        .max()
        .unwrap_or(0);
    let last_row_cards: Vec<&OverviewCardGeometry> = state
        .overview
        .cards
        .iter()
        .filter(|c| c.section_idx == sec && c.row_in_section == last_row)
        .collect();
    let max_col = last_row_cards.len().saturating_sub(1);
    let col = if direction == OverviewDirection::Left {
        max_col
    } else {
        state.overview.preferred_col.unwrap_or(0).min(max_col)
    };
    last_row_cards.get(col).map(|c| c.item.clone())
}

fn collect_visual_rows(
    cards: &[OverviewCardGeometry],
    cur_idx: usize,
) -> (Vec<(usize, usize)>, usize) {
    let mut rows = Vec::new();
    let mut cur_row_pos = 0usize;
    let mut idx = 0usize;
    while idx < cards.len() {
        let sec = cards[idx].section_idx;
        let row = cards[idx].row_in_section;
        let start = idx;
        while idx < cards.len() && same_grid_row(&cards[idx], sec, row) {
            if idx == cur_idx {
                cur_row_pos = rows.len();
            }
            idx += 1;
        }
        rows.push((start, idx - start));
    }
    (rows, cur_row_pos)
}

fn same_grid_row(card: &OverviewCardGeometry, sec: usize, row: usize) -> bool {
    card.section_idx == sec && card.row_in_section == row
}

fn move_grid_selection_vertical(
    state: &mut CompositorState,
    cur_idx: usize,
    direction: OverviewDirection,
) -> bool {
    let (rows, cur_row_pos) = collect_visual_rows(&state.overview.cards, cur_idx);
    let pref_col = state
        .overview
        .preferred_col
        .unwrap_or(state.overview.cards[cur_idx].col_in_row);
    state.overview.preferred_col = Some(pref_col);

    let target_row_pos = match direction {
        OverviewDirection::Up => cur_row_pos.saturating_sub(1),
        OverviewDirection::Down => (cur_row_pos + 1).min(rows.len() - 1),
        OverviewDirection::Left | OverviewDirection::Right => cur_row_pos,
    };
    let (row_start, row_len) = rows[target_row_pos];
    let target_col = pref_col.min(row_len.saturating_sub(1));
    select_card_at(state, row_start + target_col, false)
}

fn jump_overview_section(state: &mut CompositorState, delta: i32) -> bool {
    if delta == 0 || state.overview.is_filtered() {
        return false;
    }
    if state.overview.cards.is_empty() {
        return false;
    }
    let populated = collect_populated_sections(&state.overview.cards);
    if populated.is_empty() {
        return false;
    }
    let Some((target_sec, pref_col)) = resolve_section_jump_target(state, &populated, delta) else {
        return false;
    };
    state.overview.preferred_col = Some(pref_col);

    let row0_cards: Vec<&OverviewCardGeometry> = state
        .overview
        .cards
        .iter()
        .filter(|c| c.section_idx == target_sec && c.row_in_section == 0)
        .collect();
    let idx = pref_col.min(row0_cards.len().saturating_sub(1));
    select_optional_card(state, row0_cards.get(idx).map(|c| c.item.clone()), false)
}

fn collect_populated_sections(cards: &[OverviewCardGeometry]) -> Vec<usize> {
    let mut populated = Vec::new();
    for card in cards {
        if populated.last().copied() != Some(card.section_idx) {
            populated.push(card.section_idx);
        }
    }
    populated
}

fn resolve_section_jump_target(
    state: &CompositorState,
    populated: &[usize],
    delta: i32,
) -> Option<(usize, usize)> {
    let cur_card = state
        .overview
        .selected_item
        .as_ref()
        .and_then(|sel| state.overview.cards.iter().find(|c| &c.item == sel));
    if let Some(card) = cur_card {
        let pref = state.overview.preferred_col.unwrap_or(card.col_in_row);
        let cur_pos = populated
            .iter()
            .position(|&s| s == card.section_idx)
            .unwrap_or(0);
        let next_pos =
            (cur_pos as i64 + i64::from(delta)).clamp(0, (populated.len() - 1) as i64) as usize;
        return (next_pos != cur_pos).then_some((populated[next_pos], pref));
    }

    let origin_sec = find_origin_section_index(state);
    let sec = if delta < 0 {
        populated
            .iter()
            .rev()
            .copied()
            .find(|&s| s < origin_sec)
            .unwrap_or(populated[0])
    } else {
        populated
            .iter()
            .copied()
            .find(|&s| s > origin_sec)
            .unwrap_or(*populated.last().unwrap_or(&0))
    };
    Some((sec, state.overview.preferred_col.unwrap_or(0)))
}
