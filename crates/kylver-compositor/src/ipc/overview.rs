// SPDX-License-Identifier: MIT

//! Overview actions and their post-dispatch selection snapshot.

use kylver_core::{Action, CloseOverviewMode, OverviewDirection};
use kylver_protocol::ipc::{ControlResponse, Direction, OverviewAction};
use serde_json::json;

use crate::state::KylverState;

pub(super) fn handle(state: &mut KylverState, action: OverviewAction) -> ControlResponse {
    let message = match action {
        OverviewAction::Toggle => {
            state.dispatch(Action::ToggleOverview);
            if state.core.is_overview_active() {
                "Overview opened"
            } else {
                "Overview closed"
            }
        }
        OverviewAction::Open => {
            state.dispatch(Action::OpenOverview);
            "Overview opened"
        }
        OverviewAction::Close { confirm } => close(state, confirm),
        _ if !state.core.is_overview_active() => {
            return ControlResponse::err("Overview is not active");
        }
        OverviewAction::ConfirmPull => {
            state.dispatch(Action::CloseOverview {
                mode: CloseOverviewMode::PullToCurrent,
            });
            "Overview confirmed and pulled"
        }
        OverviewAction::MoveSelection { direction } => {
            let core_dir = match direction {
                Direction::Left => OverviewDirection::Left,
                Direction::Right => OverviewDirection::Right,
                Direction::Up => OverviewDirection::Up,
                Direction::Down => OverviewDirection::Down,
            };
            state.dispatch(Action::OverviewMoveSelection(core_dir));
            "Overview selection moved"
        }
        OverviewAction::JumpSection { delta } => {
            state.dispatch(Action::OverviewJumpSection(delta));
            "Overview section jumped"
        }
        OverviewAction::Scroll { delta_y } => {
            if !delta_y.is_finite() {
                return ControlResponse::err("scroll delta_y must be finite");
            }
            state.dispatch(Action::OverviewScrollY(delta_y));
            "Overview scrolled"
        }
        OverviewAction::SetFilter { query } => {
            state.dispatch(Action::OverviewSetFilter(query));
            if state.core.overview().filter_query.is_empty() {
                "Cleared overview filter"
            } else {
                "Overview filter updated"
            }
        }
        OverviewAction::SetStashFilter { enabled } => {
            state.dispatch(Action::OverviewSetStashFilter(enabled));
            if enabled {
                "Filtered overview to stashed windows"
            } else {
                "Cleared overview stash filter"
            }
        }
    };
    snapshot(state, message)
}

fn close(state: &mut KylverState, confirm: bool) -> &'static str {
    let mode = if confirm {
        CloseOverviewMode::Confirm
    } else {
        CloseOverviewMode::Cancel
    };
    state.dispatch(Action::CloseOverview { mode });
    if confirm {
        "Overview confirmed"
    } else {
        "Overview cancelled"
    }
}

fn snapshot(state: &KylverState, msg: &str) -> ControlResponse {
    let ov = state.core.overview();
    let stashed_window_count = state.core.stash_len();
    let (
        selected_window_id,
        window_ids,
        filter_query,
        total_window_count,
        ghost_app_ids,
        selected_ghost_app_id,
        scroll_x,
        scroll_y,
    ) = if ov.active {
        (
            ov.selected.map(|id| id.0),
            ov.items.iter().map(|id| id.0).collect::<Vec<u64>>(),
            ov.filter_query.clone(),
            ov.all_items.len(),
            ov.filtered_items
                .iter()
                .filter_map(|item| item.ghost_app_id().map(str::to_owned))
                .collect::<Vec<String>>(),
            ov.selected_item
                .as_ref()
                .and_then(|item| item.ghost_app_id().map(str::to_owned)),
            ov.camera_x,
            ov.camera_y,
        )
    } else {
        (
            None,
            Vec::new(),
            String::new(),
            0,
            Vec::new(),
            None,
            0.0_f32,
            0.0_f32,
        )
    };
    ControlResponse::ok_data(
        msg,
        json!({
            "active": ov.active,
            "workspace": ov.workspace,
            "selected_window_id": selected_window_id,
            "window_ids": window_ids,
            "filter_query": filter_query,
            "total_window_count": total_window_count,
            "ghost_app_ids": ghost_app_ids,
            "selected_ghost_app_id": selected_ghost_app_id,
            "scroll_x": scroll_x,
            "scroll_y": scroll_y,
            "stashed_window_count": stashed_window_count,
            "stash_only": ov.active && ov.stash_only,
        }),
    )
}
