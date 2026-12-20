// SPDX-License-Identifier: MIT

use super::{SsdAction, SsdApp};
use kylver_ssd::{
    OVERVIEW_EMPTY_STATE_MAX_WIDTH, OVERVIEW_EMPTY_STATE_MIN_WIDTH, OVERVIEW_FILTER_BAR_MAX_WIDTH,
    OVERVIEW_FILTER_BAR_MIN_WIDTH, OverviewEmptyStateSpec, OverviewFilterBarSpec,
    quantize_empty_state_width, quantize_filter_bar_width,
};

fn width_out_of_bounds(width: u32, max_width: u32, min: u32, max: u32) -> bool {
    !(min..=max).contains(&width) || (max_width >= min && width > max_width)
}

impl SsdApp {
    pub(super) fn check_overview(&mut self, action: SsdAction) {
        let SsdAction::CheckOverviewHud {
            query,
            matched,
            total,
            workspace,
            max_width,
        } = action
        else {
            unreachable!("expected overview HUD")
        };
        let fw = quantize_filter_bar_width(max_width);
        if width_out_of_bounds(
            fw,
            max_width,
            OVERVIEW_FILTER_BAR_MIN_WIDTH,
            OVERVIEW_FILTER_BAR_MAX_WIDTH,
        ) {
            self.invariant_err = Some((
                "filter-bar-width-bounds".to_owned(),
                format!("quantize_filter_bar_width({max_width}) = {fw}"),
            ));
        }
        let ew = quantize_empty_state_width(max_width);
        if width_out_of_bounds(
            ew,
            max_width,
            OVERVIEW_EMPTY_STATE_MIN_WIDTH,
            OVERVIEW_EMPTY_STATE_MAX_WIDTH,
        ) {
            self.invariant_err = Some((
                "empty-state-width-bounds".to_owned(),
                format!("quantize_empty_state_width({max_width}) = {ew}"),
            ));
        }
        let fb = self.engine.compile_overview_filter_bar(
            &OverviewFilterBarSpec {
                query: query.clone(),
                matched_count: matched,
                total_count: total,
                ghost_count: 0,
                workspace,
                max_width,
            },
            &self.tokens,
            self.theme_rev,
        );
        let es = self.engine.compile_overview_empty_state(
            &OverviewEmptyStateSpec {
                query,
                workspace,
                max_width,
            },
            &self.tokens,
            self.theme_rev,
        );
        if fb.instances.is_empty() || es.instances.is_empty() {
            self.invariant_err = Some((
                "overview-hud-nonempty".to_owned(),
                "overview HUD compiled zero instances".to_owned(),
            ));
        }
    }
}
