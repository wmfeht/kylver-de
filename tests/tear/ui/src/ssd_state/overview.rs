// SPDX-License-Identifier: MIT

use super::{SsdAction, SsdApp};
use kylver_core::Rect;
use kylver_ssd::{
    CompiledOverviewHud, OVERVIEW_EMPTY_STATE_HEIGHT, OVERVIEW_EMPTY_STATE_MAX_WIDTH,
    OVERVIEW_EMPTY_STATE_MIN_WIDTH, OVERVIEW_FILTER_BAR_MAX_WIDTH, OVERVIEW_FILTER_BAR_MIN_WIDTH,
    OverviewEmptyStateSpec, OverviewFilterBarSpec, OverviewHudSpec, OverviewLaunchFailureAction,
    OverviewLaunchFailureInfo, OverviewSelectedAction, OverviewStashRestoreInfo,
    OverviewTargetShortcuts, OverviewTargetStripSpec, ThemeRef, filter_bar_height,
    quantize_empty_state_width, quantize_filter_bar_width, target_strip_height, target_strip_width,
};

struct OverviewHuds {
    fb: CompiledOverviewHud,
    es: CompiledOverviewHud,
    ts: CompiledOverviewHud,
    fb_expected: (u32, u32),
    es_expected: (u32, u32),
    ts_expected: (u32, u32),
}

struct WidthBounds {
    min: u32,
    max: u32,
}

struct TargetStripParams {
    stash_only: bool,
    stash_hovered: bool,
    stash_count: usize,
    max_width: u32,
}

fn width_out_of_bounds(width: u32, max_width: u32, bounds: WidthBounds) -> bool {
    !(bounds.min..=bounds.max).contains(&width) || (max_width >= bounds.min && width > max_width)
}

fn rect_has_positive_area(rect: Rect) -> bool {
    rect.x.is_finite()
        && rect.y.is_finite()
        && rect.width.is_finite()
        && rect.height.is_finite()
        && rect.width > 0.0
        && rect.height > 0.0
}

fn rect_within(rect: Rect, bounds: (u32, u32)) -> bool {
    if !rect_has_positive_area(rect) {
        return false;
    }
    rect.x >= -0.5
        && rect.y >= -0.5
        && (rect.x + rect.width) <= bounds.0 as f32 + 1.0
        && (rect.y + rect.height) <= bounds.1 as f32 + 1.0
}

fn selected_action_from_u8(v: u8) -> OverviewSelectedAction {
    match v % 3 {
        0 => OverviewSelectedAction::Launch("Foot".to_owned()),
        1 => OverviewSelectedAction::Switch("Firefox".to_owned()),
        _ => OverviewSelectedAction::Restore {
            target: "Terminal".to_owned(),
            destination: Some("WS 2".to_owned()),
        },
    }
}

fn check_hud_dims(
    tag: &str,
    hud: &CompiledOverviewHud,
    (exp_w, exp_h): (u32, u32),
) -> Option<(String, String)> {
    if hud.width != exp_w || hud.height != exp_h {
        return Some((
            tag.to_owned(),
            format!("dims {}x{} != {exp_w}x{exp_h}", hud.width, hud.height),
        ));
    }
    None
}

impl SsdApp {
    pub(super) fn check_overview(&mut self, action: SsdAction) {
        let SsdAction::CheckOverviewHud {
            query,
            matched,
            total,
            ghost_count,
            stash_count,
            stash_only,
            stash_hovered,
            selected_action,
            workspace,
            max_width,
        } = action
        else {
            unreachable!("expected overview HUD")
        };

        let (fw, ew) = self.check_overview_widths(max_width);
        let fb_spec = OverviewFilterBarSpec {
            query: query.clone(),
            matched_count: matched,
            total_count: total,
            ghost_count,
            stash_count,
            stash_only,
            stash_hovered,
            selected_action: selected_action.map(selected_action_from_u8),
            workspace,
            max_width,
        };
        let es_spec = OverviewEmptyStateSpec {
            query,
            stash_only,
            workspace,
            max_width,
        };
        let ts_spec = build_target_strip_spec(&TargetStripParams {
            stash_only,
            stash_hovered,
            stash_count,
            max_width,
        });
        let theme = ThemeRef::new(&self.tokens, self.theme_rev);
        let huds = OverviewHuds {
            fb: self
                .engine
                .compile_overview_hud(OverviewHudSpec::FilterBar(&fb_spec), theme),
            es: self
                .engine
                .compile_overview_hud(OverviewHudSpec::EmptyState(&es_spec), theme),
            ts: self
                .engine
                .compile_overview_hud(OverviewHudSpec::TargetStrip(&ts_spec), theme),
            fb_expected: (fw, filter_bar_height(&fb_spec)),
            es_expected: (ew, OVERVIEW_EMPTY_STATE_HEIGHT),
            ts_expected: (target_strip_width(&ts_spec), target_strip_height(&ts_spec)),
        };
        self.validate_overview_huds(&huds);
    }

    fn check_overview_widths(&mut self, max_width: u32) -> (u32, u32) {
        let fw = quantize_filter_bar_width(max_width);
        if width_out_of_bounds(
            fw,
            max_width,
            WidthBounds {
                min: OVERVIEW_FILTER_BAR_MIN_WIDTH,
                max: OVERVIEW_FILTER_BAR_MAX_WIDTH,
            },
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
            WidthBounds {
                min: OVERVIEW_EMPTY_STATE_MIN_WIDTH,
                max: OVERVIEW_EMPTY_STATE_MAX_WIDTH,
            },
        ) {
            self.invariant_err = Some((
                "empty-state-width-bounds".to_owned(),
                format!("quantize_empty_state_width({max_width}) = {ew}"),
            ));
        }
        (fw, ew)
    }

    fn validate_overview_huds(&mut self, huds: &OverviewHuds) {
        let all_nonempty = !huds.fb.instances.is_empty()
            && !huds.es.instances.is_empty()
            && !huds.ts.instances.is_empty();
        if !all_nonempty {
            self.invariant_err = Some((
                "overview-hud-nonempty".to_owned(),
                "overview HUD compiled zero instances".to_owned(),
            ));
            return;
        }
        if let Some(err) = check_hud_dims("filter-bar-dimensions-match", &huds.fb, huds.fb_expected)
            .or_else(|| check_hud_dims("empty-state-dimensions-match", &huds.es, huds.es_expected))
            .or_else(|| check_hud_dims("target-strip-dimensions-match", &huds.ts, huds.ts_expected))
        {
            self.invariant_err = Some(err);
            return;
        }
        self.check_stash_button(&huds.fb);
    }

    fn check_stash_button(&mut self, fb: &CompiledOverviewHud) {
        match fb.stash_button_rect {
            Some(rect) if rect_within(rect, (fb.width, fb.height)) => {}
            other => {
                self.invariant_err = Some((
                    "filter-bar-stash-button-rect".to_owned(),
                    format!(
                        "invalid stash_button_rect {other:?} for {}x{}",
                        fb.width, fb.height
                    ),
                ));
            }
        }
    }
}

fn build_target_strip_spec(params: &TargetStripParams) -> OverviewTargetStripSpec {
    let stash_restore = params.stash_only.then(|| OverviewStashRestoreInfo {
        here_label: Some("WS 1".to_owned()),
        origin_label: Some("WS 2".to_owned()),
        fallback_note: None,
        matches_here: params.stash_count == 0,
        destination_missing: false,
    });
    let launch_failure =
        (!params.stash_only && params.stash_hovered).then(|| OverviewLaunchFailureInfo {
            error: "Command not found".to_owned(),
            hovered_action: Some(OverviewLaunchFailureAction::Retry),
        });
    OverviewTargetStripSpec {
        title: "Firefox".to_owned(),
        app_id: "firefox".to_owned(),
        origin_badge: params.stash_only.then(|| "WS 2".to_owned()),
        stashed: params.stash_only,
        revealing: None,
        notice: None,
        launch_failure,
        stash_restore,
        shortcuts: OverviewTargetShortcuts::default(),
        max_width: params.max_width,
    }
}
