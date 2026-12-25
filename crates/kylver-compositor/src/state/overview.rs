// SPDX-License-Identifier: MIT

//! Global overview pointer/scroll handling, overview card hit testing, and tabbed-window
//! indicator hit testing on [`KylverState`].

use kylver_core::{
    Action, DEFAULT_OVERVIEW_LABEL_GAP, OVERVIEW_FILTER_HUD_INSET, OverviewItemId, OverviewState,
    ReconciledWindow, Rect, WindowId, hit_test_card_or_label_scrolled,
};
use kylver_protocol::wayland::server::kylver_shell_manager_v1::PanelLayer;
use kylver_ssd::{DEFAULT_LABEL_HEIGHT, hit_test_tab_segment, quantize_label_width};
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

impl KylverState {
    fn overview_viewport_rect(&self, overview: &OverviewState) -> Rect {
        let top_hud_inset = if overview.filter_query.is_empty() {
            0.0
        } else {
            OVERVIEW_FILTER_HUD_INSET
        };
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
            }
        } else if delta.x != 0.0 {
            self.dispatch(Action::OverviewPanCamera(-delta.x as f32));
        }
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
        if self.core.overview().hovered_item.is_some() {
            self.dispatch(Action::OverviewHoverItem(None));
        }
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

        let hovered = if over_badge {
            None
        } else {
            self.overview_item_at(next.x as f32, next.y as f32)
        };
        if hovered != self.core.overview().hovered_item {
            self.dispatch(Action::OverviewHoverItem(hovered));
        }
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
