// SPDX-License-Identifier: MIT

//! Global overview pointer/scroll handling, overview card hit testing, and tabbed-window
//! indicator hit testing on [`KylverState`].

use kylver_core::{
    Action, DEFAULT_OVERVIEW_LABEL_GAP, OVERVIEW_FILTER_BAR_TOP_MARGIN, OVERVIEW_FILTER_HUD_INSET,
    OverviewItemId, OverviewLaunchFailure, OverviewSectionHeaderGeometry, OverviewState,
    ReconciledWindow, Rect, SECTION_HEADER_GAP, SECTION_HEADER_HEIGHT, WindowId,
    hit_test_card_or_label_scrolled,
};
use kylver_protocol::wayland::server::kylver_shell_manager_v1::PanelLayer;
use kylver_ssd::{
    DEFAULT_LABEL_HEIGHT, OVERVIEW_EMPTY_STATE_HEIGHT, OVERVIEW_EMPTY_WORKSPACE_HINT_HEIGHT,
    OverviewFilterBarSpec, OverviewHudSpec, OverviewLaunchFailureAction, OverviewLaunchFailureInfo,
    OverviewSelectedAction, OverviewTargetShortcuts, OverviewTargetStripSpec, ThemeRef,
    hit_test_tab_segment, quantize_empty_state_width, quantize_label_width,
    quantize_section_header_width,
};
use smithay::{
    input::pointer::MotionEvent,
    utils::{Logical, Point, SERIAL_COUNTER},
};

use crate::shell_protocol::panel_layer_rank;

use super::KylverState;

fn is_visible_entry_hit_testable(entry: &ReconciledWindow) -> bool {
    !entry.outgoing && !entry.pose.hidden && entry.pose.opacity > 0.01
}

fn finite_non_zero_delta(val: f64) -> Option<f32> {
    (val != 0.0 && val.is_finite()).then_some(val as f32)
}

fn fallback_card_or_label_contains(
    pose: &kylver_core::WindowPose,
    pt: Point<f32, Logical>,
) -> bool {
    let vis_w_f = (pose.rect.width * pose.scale).max(1.0);
    let vis_h_f = (pose.rect.height * pose.scale).max(1.0);
    let vis_x_f = pose.rect.x + (pose.rect.width - vis_w_f) * pose.anchor.x;
    let vis_y_f = pose.rect.y + (pose.rect.height - vis_h_f) * pose.anchor.y;

    let card_rect = Rect::new(vis_x_f, vis_y_f, vis_w_f, vis_h_f);
    if card_rect.contains(pt.x, pt.y) {
        return true;
    }
    let label_w = quantize_label_width(vis_w_f.round().max(1.0) as u32) as f32;
    let label_h = DEFAULT_LABEL_HEIGHT as f32;
    let label_x = vis_x_f + (vis_w_f - label_w) * 0.5;
    let label_y = vis_y_f + vis_h_f + DEFAULT_OVERVIEW_LABEL_GAP;
    Rect::new(label_x, label_y, label_w, label_h).contains(pt.x, pt.y)
}

struct TabHitContext<'a> {
    pt: Point<f32, Logical>,
    tokens: &'a kylver_tokens::SemanticTokens,
    theme_rev: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OverviewFilterBarHit {
    None,
    Bar,
    StashToggle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OverviewTargetStripHit {
    None,
    Strip,
    Retry,
    EditSearch,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct OverviewBarPlacement {
    pub(crate) viewport_w: f32,
    pub(crate) top_inset: i32,
    pub(crate) bar_w: f32,
    pub(crate) bar_h: f32,
}

pub(crate) fn overview_filter_bar_rect(placement: OverviewBarPlacement) -> Rect {
    Rect::new(
        (placement.viewport_w - placement.bar_w) * 0.5,
        (placement.top_inset + OVERVIEW_FILTER_BAR_TOP_MARGIN) as f32,
        placement.bar_w,
        placement.bar_h,
    )
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct OverviewEmptyStatePlacement {
    pub(crate) viewport_w: f32,
    pub(crate) viewport_h: f32,
    pub(crate) avail_top: f32,
    pub(crate) empty_w: f32,
    pub(crate) empty_h: f32,
}

pub(crate) fn overview_empty_state_rect(placement: OverviewEmptyStatePlacement) -> Rect {
    let ew = placement.empty_w.max(1.0);
    let eh = placement.empty_h.max(1.0);
    let stage_h = (placement.viewport_h - placement.avail_top).max(eh);
    Rect::new(
        (placement.viewport_w - ew) * 0.5,
        placement.avail_top + (stage_h - eh) * 0.5,
        ew,
        eh,
    )
}

pub(crate) fn overview_empty_workspace_hint_rect(
    sec: &OverviewSectionHeaderGeometry,
    scroll: (f32, f32),
) -> Rect {
    let width_px = sec.rect.width.round().max(1.0) as u32;
    let cw = quantize_section_header_width(width_px) as f32;
    Rect::new(
        sec.rect.x - scroll.0,
        sec.rect.y + SECTION_HEADER_HEIGHT + SECTION_HEADER_GAP - scroll.1,
        cw.min(sec.rect.width),
        OVERVIEW_EMPTY_WORKSPACE_HINT_HEIGHT as f32,
    )
}

#[derive(Debug, Clone, Copy)]
struct OverviewOutputMetrics {
    origin_x: f32,
    origin_y: f32,
    width: f32,
    height: f32,
    top_inset: i32,
}

fn is_finite_point(pt: Point<f32, Logical>) -> bool {
    pt.x.is_finite() && pt.y.is_finite()
}

fn bar_hit_for_rect(
    bar_rect: Rect,
    stash_chip: Option<Rect>,
    pt: Point<f32, Logical>,
) -> OverviewFilterBarHit {
    if !bar_rect.contains(pt.x, pt.y) {
        return OverviewFilterBarHit::None;
    }
    let hit_chip = stash_chip.is_some_and(|chip| {
        Rect::new(
            bar_rect.x + chip.x,
            bar_rect.y + chip.y,
            chip.width,
            chip.height,
        )
        .contains(pt.x, pt.y)
    });
    if hit_chip {
        OverviewFilterBarHit::StashToggle
    } else {
        OverviewFilterBarHit::Bar
    }
}

fn non_empty_trimmed(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn non_empty_trimmed_matches(value: &str, target: &str) -> bool {
    non_empty_trimmed(value).is_some_and(|trimmed| trimmed.eq_ignore_ascii_case(target))
}

fn entry_matches_fallback(
    entry: &kylver_core::AppCatalogEntry,
    trimmed_app: &str,
    leaf: Option<&str>,
) -> bool {
    entry.desktop_id.eq_ignore_ascii_case(trimmed_app)
        || leaf.is_some_and(|leaf| {
            non_empty_trimmed_matches(&entry.exec_basename, leaf)
                || non_empty_trimmed_matches(&entry.app_id, leaf)
        })
}

fn named_catalog_entry(
    catalog: &[kylver_core::AppCatalogEntry],
    predicate: impl Fn(&kylver_core::AppCatalogEntry) -> bool,
) -> Option<&str> {
    catalog
        .iter()
        .filter(|entry| predicate(entry))
        .find_map(|entry| non_empty_trimmed(&entry.name))
}

pub(super) fn catalog_name_for_window(state: &KylverState, app_id: &str) -> Option<String> {
    let trimmed_app = non_empty_trimmed(app_id)?;
    let leaf = trimmed_app
        .rsplit(['.', '/'])
        .next()
        .and_then(non_empty_trimmed);
    let catalog = state.core.app_catalog();
    named_catalog_entry(catalog, |entry| {
        non_empty_trimmed_matches(&entry.app_id, trimmed_app)
    })
    .or_else(|| {
        named_catalog_entry(catalog, |entry| {
            entry_matches_fallback(entry, trimmed_app, leaf)
        })
    })
    .map(str::to_owned)
}

pub(super) fn resolve_window_action_target(state: &KylverState, win_id: WindowId) -> String {
    let (app_id, title) = state.windows.get(&win_id).map_or_else(
        || {
            state.core.window(win_id).map_or_else(
                || (String::new(), String::new()),
                |w| (w.app_id.clone(), w.title.clone()),
            )
        },
        crate::state::managed_window_metadata,
    );
    if let Some(name) = catalog_name_for_window(state, &app_id) {
        return name;
    }
    if let Some(title) = non_empty_trimmed(&title) {
        return title.to_owned();
    }
    let leaf = app_id.rsplit(['.', '/']).next().unwrap_or(&app_id);
    non_empty_trimmed(leaf).unwrap_or("window").to_owned()
}

pub(super) fn resolve_ghost_action_target(state: &KylverState, desktop_id: &str) -> String {
    let meta = state.ghost_app_meta(desktop_id);
    if let Some(name) = meta
        .as_ref()
        .and_then(|m| non_empty_trimmed(&m.name).or_else(|| non_empty_trimmed(&m.app_id)))
    {
        return name.to_owned();
    }
    if let Some(name) = state
        .core
        .app_catalog()
        .iter()
        .find(|entry| entry.desktop_id == desktop_id)
        .and_then(|e| non_empty_trimmed(&e.name).or_else(|| non_empty_trimmed(&e.app_id)))
    {
        return name.to_owned();
    }
    non_empty_trimmed(desktop_id).unwrap_or("app").to_owned()
}

fn resolve_overview_selected_action(
    state: &KylverState,
    ghost_count: usize,
) -> Option<OverviewSelectedAction> {
    if ghost_count == 0 {
        return None;
    }
    match state.core.overview().selected_item.as_ref()? {
        OverviewItemId::GhostApp(desktop_id) => Some(OverviewSelectedAction::Launch(
            resolve_ghost_action_target(state, desktop_id),
        )),
        OverviewItemId::Window(win_id) => {
            let target = resolve_window_action_target(state, *win_id);
            if state.core.is_window_stashed(*win_id) {
                let plan = state.core.stash_restore_plan(*win_id)?;
                if plan.destination_missing() {
                    return None;
                }
                Some(OverviewSelectedAction::Restore {
                    target,
                    destination: plan.here_destination_label(),
                })
            } else {
                Some(OverviewSelectedAction::Switch(target))
            }
        }
    }
}

pub(crate) fn build_overview_launch_failure_spec(
    state: &KylverState,
    failure: &OverviewLaunchFailure,
    max_width: u32,
) -> OverviewTargetStripSpec {
    OverviewTargetStripSpec {
        title: format!("Failed to launch {}", failure.attempt.app_label),
        app_id: failure.attempt.desktop_id.clone(),
        origin_badge: Some("FAILED".to_owned()),
        stashed: false,
        revealing: None,
        notice: None,
        launch_failure: Some(OverviewLaunchFailureInfo {
            error: failure.error.clone(),
            hovered_action: state.overview_launch_button_hovered,
        }),
        stash_restore: None,
        shortcuts: OverviewTargetShortcuts::default(),
        max_width,
    }
}

pub(crate) fn build_overview_filter_bar_spec(
    state: &KylverState,
    max_width: u32,
) -> OverviewFilterBarSpec {
    let overview = state.core.overview();
    let stash_count = state.core.stash_len();
    let ghost_count = overview
        .filtered_items
        .iter()
        .filter(|item| item.ghost_app_id().is_some())
        .count();
    let total_count = if overview.stash_only {
        stash_count
    } else {
        overview.all_items.len()
    };
    let selected_action = resolve_overview_selected_action(state, ghost_count);
    OverviewFilterBarSpec {
        query: overview.filter_query.clone(),
        matched_count: overview.items.len(),
        total_count,
        ghost_count,
        stash_count,
        stash_only: overview.stash_only,
        stash_hovered: state.overview_stash_hovered,
        selected_action,
        workspace: overview.workspace,
        max_width,
    }
}

impl KylverState {
    fn overview_output_metrics(&self) -> OverviewOutputMetrics {
        match self.core.output(self.core.focused_output()) {
            Some(o) => OverviewOutputMetrics {
                origin_x: o.logical_rect.x,
                origin_y: o.logical_rect.y,
                width: o.logical_rect.width.max(1.0),
                height: o.logical_rect.height.max(1.0),
                top_inset: o.insets.top.max(0),
            },
            None => {
                let sz = self.core.output_size();
                OverviewOutputMetrics {
                    origin_x: 0.0,
                    origin_y: 0.0,
                    width: sz.width.max(1) as f32,
                    height: sz.height.max(1) as f32,
                    top_inset: self.core.top_inset().max(0),
                }
            }
        }
    }

    fn compiled_overview_filter_bar(&mut self) -> (Rect, Option<Rect>) {
        let metrics = self.overview_output_metrics();
        let max_hud_width = (metrics.width.round().max(1.0) as u32)
            .saturating_sub(48)
            .max(1);
        let spec = build_overview_filter_bar_spec(self, max_hud_width);
        let snap = self.theme_store.snapshot();
        let theme_rev = snap.revision ^ self.decoration_registry.revision().rotate_left(32);
        let compiled = self.ssd_engine.compile_overview_hud(
            OverviewHudSpec::FilterBar(&spec),
            ThemeRef::new(&snap.tokens, theme_rev),
        );
        let local_bar = overview_filter_bar_rect(OverviewBarPlacement {
            viewport_w: metrics.width,
            top_inset: metrics.top_inset,
            bar_w: compiled.width as f32,
            bar_h: compiled.height as f32,
        });
        let bar_rect = Rect::new(
            metrics.origin_x + local_bar.x,
            metrics.origin_y + local_bar.y,
            local_bar.width,
            local_bar.height,
        );
        (bar_rect, compiled.stash_button_rect)
    }

    pub(crate) fn overview_filter_bar_hit(
        &mut self,
        pt: Point<f32, Logical>,
    ) -> OverviewFilterBarHit {
        if !self.core.is_overview_active() || !is_finite_point(pt) {
            return OverviewFilterBarHit::None;
        }
        let (bar_rect, stash_chip) = self.compiled_overview_filter_bar();
        bar_hit_for_rect(bar_rect, stash_chip, pt)
    }

    fn compiled_overview_launch_failure_strip(
        &mut self,
    ) -> Option<(Rect, Option<Rect>, Option<Rect>)> {
        let failure = self.core.overview().launch_failure.clone()?;
        let metrics = self.overview_output_metrics();
        let max_width = (metrics.width.round().max(1.0) as u32)
            .saturating_sub(48)
            .max(1);
        let spec = build_overview_launch_failure_spec(self, &failure, max_width);
        let snap = self.theme_store.snapshot();
        let theme_rev = snap.revision ^ self.decoration_registry.revision().rotate_left(32);
        let compiled = self.ssd_engine.compile_overview_hud(
            OverviewHudSpec::TargetStrip(&spec),
            ThemeRef::new(&snap.tokens, theme_rev),
        );
        let local = crate::backend::scene::overview_target_strip_rect(
            crate::backend::scene::OverviewStripPlacement {
                viewport_w: metrics.width,
                viewport_h: metrics.height,
                avail_top: metrics.top_inset as f32 + OVERVIEW_FILTER_HUD_INSET,
                strip_w: compiled.width as f32,
                strip_h: compiled.height as f32,
            },
        );
        let strip_rect = Rect::new(
            metrics.origin_x + local.x,
            metrics.origin_y + local.y,
            local.width,
            local.height,
        );
        Some((
            strip_rect,
            compiled.retry_button_rect,
            compiled.edit_search_button_rect,
        ))
    }

    pub(crate) fn overview_launch_failure_hit(
        &mut self,
        pt: Point<f32, Logical>,
    ) -> OverviewTargetStripHit {
        if !self.core.is_overview_active() || !is_finite_point(pt) {
            return OverviewTargetStripHit::None;
        }
        let Some((strip_rect, retry_rect, edit_rect)) =
            self.compiled_overview_launch_failure_strip()
        else {
            return OverviewTargetStripHit::None;
        };
        if !strip_rect.contains(pt.x, pt.y) {
            return OverviewTargetStripHit::None;
        }
        let contains_local = |local: Option<Rect>| {
            local.is_some_and(|r| {
                Rect::new(strip_rect.x + r.x, strip_rect.y + r.y, r.width, r.height)
                    .contains(pt.x, pt.y)
            })
        };
        if contains_local(retry_rect) {
            OverviewTargetStripHit::Retry
        } else if contains_local(edit_rect) {
            OverviewTargetStripHit::EditSearch
        } else {
            OverviewTargetStripHit::Strip
        }
    }

    #[cfg(test)]
    pub(crate) fn overview_launch_failure_button_rect(
        &mut self,
        action: OverviewLaunchFailureAction,
    ) -> Option<Rect> {
        let (strip_rect, retry_rect, edit_rect) = self.compiled_overview_launch_failure_strip()?;
        let local = match action {
            OverviewLaunchFailureAction::Retry => retry_rect?,
            OverviewLaunchFailureAction::EditSearch => edit_rect?,
        };
        Some(Rect::new(
            strip_rect.x + local.x,
            strip_rect.y + local.y,
            local.width,
            local.height,
        ))
    }

    pub(crate) fn overview_empty_state_bounds(&self) -> Option<Rect> {
        if !self.core.is_overview_active() {
            return None;
        }
        let overview = self.core.overview();
        let show_empty = overview.is_filtered() && overview.filtered_items.is_empty();
        if !show_empty {
            return None;
        }
        let metrics = self.overview_output_metrics();
        let max_hud_width = (metrics.width.round().max(1.0) as u32)
            .saturating_sub(48)
            .max(1);
        let avail_top = metrics.top_inset as f32 + OVERVIEW_FILTER_HUD_INSET;
        let local = overview_empty_state_rect(OverviewEmptyStatePlacement {
            viewport_w: metrics.width,
            viewport_h: metrics.height,
            avail_top,
            empty_w: quantize_empty_state_width(max_hud_width) as f32,
            empty_h: OVERVIEW_EMPTY_STATE_HEIGHT as f32,
        });
        Some(Rect::new(
            metrics.origin_x + local.x,
            metrics.origin_y + local.y,
            local.width,
            local.height,
        ))
    }

    pub(crate) fn overview_empty_state_contains(&self, pt: Point<f32, Logical>) -> bool {
        is_finite_point(pt)
            && self
                .overview_empty_state_bounds()
                .is_some_and(|rect| rect.contains(pt.x, pt.y))
    }

    pub(crate) fn overview_empty_workspace_hint_contains(&self, pt: Point<f32, Logical>) -> bool {
        if !self.core.is_overview_active() || !is_finite_point(pt) {
            return false;
        }
        let overview = self.core.overview();
        if !self.point_in_overview_viewport(overview, pt) {
            return false;
        }
        let scroll = self.reconciler.overview_scroll_offset();
        overview
            .sections
            .iter()
            .filter(|sec| sec.is_empty_placeholder)
            .any(|sec| overview_empty_workspace_hint_rect(sec, scroll).contains(pt.x, pt.y))
    }

    #[cfg(test)]
    pub(crate) fn overview_filter_bar_bounds(&mut self) -> Option<Rect> {
        self.core
            .is_overview_active()
            .then(|| self.compiled_overview_filter_bar().0)
    }

    #[cfg(test)]
    pub(crate) fn overview_empty_workspace_hint_bounds(&self) -> Vec<Rect> {
        if !self.core.is_overview_active() {
            return Vec::new();
        }
        let scroll = self.reconciler.overview_scroll_offset();
        self.core
            .overview()
            .sections
            .iter()
            .filter(|sec| sec.is_empty_placeholder)
            .map(|sec| overview_empty_workspace_hint_rect(sec, scroll))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn overview_stash_control_rect(&mut self) -> Option<Rect> {
        if !self.core.is_overview_active() {
            return None;
        }
        let (bar_rect, stash_chip) = self.compiled_overview_filter_bar();
        stash_chip.map(|chip| {
            Rect::new(
                bar_rect.x + chip.x,
                bar_rect.y + chip.y,
                chip.width,
                chip.height,
            )
        })
    }

    fn overview_viewport_rect(&self, _overview: &OverviewState) -> Rect {
        let top_hud_inset = OVERVIEW_FILTER_HUD_INSET;
        match self.core.output(self.core.focused_output()) {
            Some(o) => {
                let top_clip = o.insets.top.max(0) as f32 + top_hud_inset;
                Rect::new(
                    o.logical_rect.x,
                    o.logical_rect.y + top_clip,
                    o.logical_rect.width,
                    (o.logical_rect.height - top_clip).max(0.0),
                )
            }
            None => {
                let sz = self.core.output_size();
                let top_clip = self.core.top_inset().max(0) as f32 + top_hud_inset;
                Rect::new(
                    0.0,
                    top_clip,
                    sz.width.max(1) as f32,
                    (sz.height.max(1) as f32 - top_clip).max(0.0),
                )
            }
        }
    }

    fn fallback_overview_preview_item_at(
        &self,
        overview: &OverviewState,
        pt: Point<f32, Logical>,
    ) -> Option<OverviewItemId> {
        for entry in self
            .reconciler
            .visible_windows(&self.core)
            .into_iter()
            .rev()
        {
            if !is_visible_entry_hit_testable(&entry) || !overview.items.contains(&entry.id) {
                continue;
            }
            if fallback_card_or_label_contains(&entry.pose, pt) {
                return Some(OverviewItemId::Window(entry.id));
            }
        }
        None
    }

    fn point_in_overview_viewport(
        &self,
        overview: &OverviewState,
        pt: Point<f32, Logical>,
    ) -> bool {
        if !pt.x.is_finite() || !pt.y.is_finite() {
            return false;
        }
        self.overview_viewport_rect(overview).contains(pt.x, pt.y)
    }

    /// Hit-tests currently matched global overview items (preview and label for window cards;
    /// visible square card frame and label for ghost launcher cards) against global logical
    /// `(px, py)` using the live spring-reconciled overview scroll offset `(scroll_x, scroll_y)`
    /// and respecting the overview viewport top clip boundary.
    #[must_use]
    pub fn overview_item_at(&self, px: f32, py: f32) -> Option<OverviewItemId> {
        if !self.core.is_overview_active() {
            return None;
        }
        let overview = self.core.overview();
        let pt: Point<f32, Logical> = (px, py).into();
        if overview.filtered_items.is_empty() || !self.point_in_overview_viewport(overview, pt) {
            return None;
        }

        let (scroll_x, scroll_y) = self.reconciler.overview_scroll_offset();
        if let Some(hit) =
            hit_test_card_or_label_scrolled(&overview.cards, scroll_x, scroll_y, px, py)
            && overview.filtered_items.contains(&hit)
        {
            return Some(hit);
        }
        if overview.cards.is_empty() {
            return self.fallback_overview_preview_item_at(overview, pt);
        }
        None
    }

    /// Hit-tests currently matched global overview window cards and their underneath label pills
    /// front-to-back using live spring-reconciled scroll offsets, strictly ignoring outgoing
    /// workspace windows, filtered-out cards, ghost items, and hidden/faded windows.
    #[must_use]
    pub fn overview_window_at(&self, px: f32, py: f32) -> Option<WindowId> {
        self.overview_item_at(px, py)
            .and_then(|item| item.window_id())
    }

    /// Dispatches a mouse wheel / 2-finger scroll axis delta while overview mode is active:
    /// vertical scroll in the unfiltered multi-workspace grid (`OverviewScrollY`), or horizontal
    /// camera pan in the filtered single centered row (`OverviewPanCamera`).
    pub(crate) fn handle_overview_scroll_axis(&mut self, horizontal: f64, vertical: f64) {
        if self.core.is_locked() || !self.core.is_overview_active() {
            return;
        }
        if !self.core.overview().is_filtered() {
            if let Some(delta) = finite_non_zero_delta(vertical) {
                self.dispatch(Action::OverviewScrollY(delta * 2.5));
            }
            return;
        }
        let primary = if horizontal.abs() > vertical.abs() {
            horizontal
        } else {
            vertical
        };
        if let Some(delta) = finite_non_zero_delta(primary) {
            self.dispatch(Action::OverviewPanCamera(delta * 2.5));
        }
    }

    fn apply_overview_pan_drag(&mut self, delta: Point<f64, Logical>) {
        self.sync_cursor_output_membership();
        if !self.core.overview().is_filtered() {
            if delta.y != 0.0 {
                self.dispatch(Action::OverviewScrollY(-delta.y as f32));
                return;
            }
        } else if delta.x != 0.0 {
            self.dispatch(Action::OverviewPanCamera(-delta.x as f32));
            return;
        }
        self.refresh_overview_hover_from_pointer();
    }

    fn set_overview_stash_hovered(&mut self, hovered: bool) {
        if self.overview_stash_hovered != hovered {
            self.overview_stash_hovered = hovered;
            self.decorations_dirty = true;
            self.needs_redraw = true;
        }
    }

    fn set_overview_launch_button_hovered(&mut self, hovered: Option<OverviewLaunchFailureAction>) {
        if self.overview_launch_button_hovered != hovered {
            self.overview_launch_button_hovered = hovered;
            self.decorations_dirty = true;
            self.needs_redraw = true;
        }
    }

    fn apply_overview_hover_item(&mut self, hovered: Option<OverviewItemId>) {
        if hovered == self.core.overview().hovered_item {
            return;
        }
        let _ = kylver_core::reduce_with_layout(
            &mut self.core,
            Action::OverviewHoverItem(hovered),
            Some(&mut self.layout_registry),
        );
        self.decorations_dirty = true;
        self.needs_redraw = true;
    }

    fn clear_overview_hover(&mut self) {
        self.apply_overview_hover_item(None);
        self.set_overview_stash_hovered(false);
        self.set_overview_launch_button_hovered(None);
    }

    pub(crate) fn refresh_overview_hover_from_pointer(&mut self) {
        if self.core.is_locked() || !self.core.is_overview_active() {
            return;
        }
        let pos = self.pointer_location;
        let over_badge = self.broker_badge_contains(pos);
        if !over_badge
            && self
                .shell_panel_under_pointer_in_layers(
                    panel_layer_rank(PanelLayer::Bar),
                    panel_layer_rank(PanelLayer::Overlay),
                )
                .is_some()
        {
            self.clear_overview_hover();
            return;
        }
        self.update_overview_hover(over_badge, pos);
    }

    fn forward_overview_motion_to_panel(
        &mut self,
        panel_hit: (crate::focus::FocusTarget, Point<f64, Logical>),
        next: Point<f64, Logical>,
        time_msec: u32,
    ) {
        let serial = SERIAL_COUNTER.next_serial();
        self.record_pointer_motion_target(Some(&panel_hit), next);
        let pointer = self.pointer.clone();
        pointer.motion(
            self,
            Some(panel_hit),
            &MotionEvent {
                location: next,
                serial,
                time: time_msec,
            },
        );
        pointer.frame(self);
        self.sync_cursor_output_membership();
        self.clear_overview_hover();
    }

    fn overview_chrome_hits(
        &mut self,
        over_badge: bool,
        pt: Point<f32, Logical>,
    ) -> (OverviewFilterBarHit, OverviewTargetStripHit) {
        if over_badge {
            return (OverviewFilterBarHit::None, OverviewTargetStripHit::None);
        }
        let bar_hit = self.overview_filter_bar_hit(pt);
        if bar_hit != OverviewFilterBarHit::None {
            return (bar_hit, OverviewTargetStripHit::None);
        }
        (bar_hit, self.overview_launch_failure_hit(pt))
    }

    fn update_overview_hover(&mut self, over_badge: bool, next: Point<f64, Logical>) {
        let pt = (next.x as f32, next.y as f32).into();
        let (bar_hit, strip_hit) = self.overview_chrome_hits(over_badge, pt);
        self.set_overview_stash_hovered(bar_hit == OverviewFilterBarHit::StashToggle);
        self.set_overview_launch_button_hovered(match strip_hit {
            OverviewTargetStripHit::Retry => Some(OverviewLaunchFailureAction::Retry),
            OverviewTargetStripHit::EditSearch => Some(OverviewLaunchFailureAction::EditSearch),
            OverviewTargetStripHit::None | OverviewTargetStripHit::Strip => None,
        });
        let blocked = over_badge
            || bar_hit != OverviewFilterBarHit::None
            || strip_hit != OverviewTargetStripHit::None;
        let hovered = (!blocked)
            .then(|| self.overview_item_at(pt.x, pt.y))
            .flatten();
        self.apply_overview_hover_item(hovered);
    }

    pub(super) fn handle_overview_pointer_motion(
        &mut self,
        next: Point<f64, Logical>,
        delta: Point<f64, Logical>,
        time_msec: u32,
    ) {
        self.auto_centered_pointer = None;
        self.pointer_location = next;
        self.sync_image_copy_cursors();
        self.needs_redraw = true;
        if self.shell.is_capture_overlay_visible() {
            self.overview_pan_drag = false;
        }
        if self.overview_pan_drag {
            self.apply_overview_pan_drag(delta);
            return;
        }

        let over_badge = self.broker_badge_contains(next);
        if !over_badge
            && let Some(panel_hit) = self.shell_panel_under_pointer_in_layers(
                panel_layer_rank(PanelLayer::Bar),
                panel_layer_rank(PanelLayer::Overlay),
            )
        {
            self.forward_overview_motion_to_panel(panel_hit, next, time_msec);
            return;
        }

        if self.pointer.current_focus().is_some() {
            let serial = SERIAL_COUNTER.next_serial();
            self.last_pointer_surface_local = None;
            let pointer = self.pointer.clone();
            pointer.motion(
                self,
                None,
                &MotionEvent {
                    location: next,
                    serial,
                    time: time_msec,
                },
            );
            pointer.frame(self);
        }
        self.sync_cursor_output_membership();
        self.update_overview_hover(over_badge, next);
    }

    fn hit_test_tab_strip_entry(
        &self,
        entry: &ReconciledWindow,
        ctx: &TabHitContext<'_>,
    ) -> Option<Option<WindowId>> {
        if !is_visible_entry_hit_testable(entry) {
            return None;
        }
        let pose = &entry.pose;
        let vis_w_f = (pose.rect.width * pose.scale).max(1.0);
        let vis_h_f = (pose.rect.height * pose.scale).max(1.0);
        let vis_x_f = pose.rect.x + (pose.rect.width - vis_w_f) * pose.anchor.x;
        let vis_y_f = pose.rect.y + (pose.rect.height - vis_h_f) * pose.anchor.y;

        if let Some(ref spec) = pose.tab_strip {
            let compiled = self.ssd_engine.compile_tab_indicator(
                spec,
                vis_w_f.round().max(1.0) as u32,
                vis_h_f.round().max(1.0) as u32,
                ctx.tokens,
                ctx.theme_rev,
            );
            if let Some(clicked_id) = compiled
                .and_then(|c| hit_test_tab_segment(&c, ctx.pt.x - vis_x_f, ctx.pt.y - vis_y_f))
            {
                return Some(Some(clicked_id));
            }
        }
        Rect::new(vis_x_f, vis_y_f, vis_w_f, vis_h_f)
            .contains(ctx.pt.x, ctx.pt.y)
            .then_some(None)
    }

    pub(super) fn tab_indicator_window_at(&self, px: f32, py: f32) -> Option<WindowId> {
        if self.core.is_overview_active() {
            return None;
        }
        let snap = self.theme_store.snapshot();
        let ctx = TabHitContext {
            pt: (px, py).into(),
            tokens: &snap.tokens,
            theme_rev: snap.revision ^ self.decoration_registry.revision().rotate_left(32),
        };

        for entry in self
            .reconciler
            .visible_windows(&self.core)
            .into_iter()
            .rev()
        {
            if let Some(result) = self.hit_test_tab_strip_entry(&entry, &ctx) {
                return result;
            }
        }
        None
    }
}
