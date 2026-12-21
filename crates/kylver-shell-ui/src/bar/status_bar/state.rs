// SPDX-License-Identifier: MIT

//! Reactive Rune state, layout cache and live theme updates.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use kylver_kit::{fonts::ShellFonts, look::KylverLook};
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::{ScrollbarsConfig, ServiceSlice, ShellSnapshot};
use kylver_shell_core::{
    BarAnchorRegistry, BarEdge, LogicalRect, NotchSpec, ShellAction, ShellDispatcher,
    SurfaceContext,
};
use rune::{Cx, El, Tx};

use super::anchors::BarAnchorTransform;
use super::commands::CommandTarget;
use super::layout::{self, BarLayout, valid_local_rect};
use super::render::render_status_bar;
use super::{RenderBarParams, RightIndicatorsHook, StatusBarActionSink, ZoneIndicatorsHook};
use crate::bar::chrome::{BarBackgroundMode, BarMetrics, bar_glass_spec};

/// Concrete Rune state owned by [`kylver_shell_core::RunePanelComponent<StatusBarState>`] for a mounted status bar.
pub struct StatusBarState {
    /// Stable panel identifier (e.g. `"bar:DP-1"` or [`super::STATUS_BAR_ID`]).
    pub panel_id: String,
    /// Latest reactive surface context pushed by `ShellHost`.
    pub ctx: SurfaceContext,
    /// Cached [`KylverLook`] rebuilt whenever `theme.revision`, `decoration.revision`, or
    /// `[scrollbars]` config changes.
    pub look: KylverLook,
    last_theme_revision: u64,
    last_decoration_revision: u64,
    last_scrollbars: ScrollbarsConfig,
    edge_override: Option<BarEdge>,
    background_override: Option<BarBackgroundMode>,
    metrics_override: Option<BarMetrics>,
    notch: Option<NotchSpec>,
    min_workspaces_override: Option<u32>,
    visible: bool,
    /// Pending [`ShellAction`]s queued by Rune button handlers and drained into [`ShellDispatcher`].
    pub queued_actions: Vec<ShellAction>,
    pending_tooltip_sync: Option<Arc<Mutex<Option<ShellAction>>>>,
    right_indicators: Option<RightIndicatorsHook>,
    zone_indicators: Option<ZoneIndicatorsHook>,
    bar_anchors: Option<Arc<BarAnchorRegistry>>,
    layout_rects: HashMap<String, LogicalRect>,
    explicit_fonts: Option<ShellFonts>,
}

impl std::fmt::Debug for StatusBarState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StatusBarState")
            .field("panel_id", &self.panel_id)
            .field("visible", &self.visible)
            .field("edge_override", &self.edge_override)
            .field("background_override", &self.background_override)
            .field("metrics_override", &self.metrics_override)
            .field("notch", &self.notch)
            .field("min_workspaces_override", &self.min_workspaces_override)
            .field("queued_actions", &self.queued_actions)
            .finish_non_exhaustive()
    }
}

impl StatusBarState {
    /// Creates a new [`StatusBarState`] initialized from `initial_ctx`.
    #[must_use]
    pub fn new(initial_ctx: SurfaceContext) -> Self {
        let panel_id = initial_ctx.panel_id.clone();
        let look = crate::look_from_snapshot(&initial_ctx.snapshot);
        let last_theme_revision = initial_ctx.snapshot.theme.revision;
        let last_decoration_revision = initial_ctx.snapshot.decoration.revision;
        let last_scrollbars = initial_ctx.snapshot.config.scrollbars.clone();
        let visible = initial_ctx.visible;
        Self {
            panel_id,
            ctx: initial_ctx,
            look,
            last_theme_revision,
            last_decoration_revision,
            last_scrollbars,
            edge_override: None,
            background_override: None,
            metrics_override: None,
            notch: None,
            min_workspaces_override: None,
            visible,
            queued_actions: Vec::new(),
            pending_tooltip_sync: None,
            right_indicators: None,
            zone_indicators: None,
            bar_anchors: None,
            layout_rects: HashMap::new(),
            explicit_fonts: None,
        }
    }

    /// Overrides the bar screen edge (when `None`, tracks `snapshot.config.bar.position`).
    #[must_use]
    pub const fn with_edge_override(mut self, edge: Option<BarEdge>) -> Self {
        self.edge_override = edge;
        self
    }

    /// Overrides the bar background mode (when `None`, tracks `snapshot.config.bar.background`).
    #[must_use]
    pub const fn with_background_override(mut self, mode: Option<BarBackgroundMode>) -> Self {
        self.background_override = mode;
        self
    }

    /// Overrides the bar layout metrics (when `None`, derives metrics from the active theme and
    /// `config.bar.bar_height_scale`).
    #[must_use]
    pub const fn with_metrics_override(mut self, metrics: Option<BarMetrics>) -> Self {
        self.metrics_override = metrics;
        self
    }

    /// Configures a hardware display cutout [`NotchSpec`] for this output.
    #[must_use]
    pub fn with_notch(mut self, notch: Option<NotchSpec>) -> Self {
        self.notch = notch;
        self
    }

    /// Sets an explicit minimum number of workspace pills rendered (`>= 1`).
    #[must_use]
    pub const fn with_min_workspaces(mut self, min_workspaces: u32) -> Self {
        self.min_workspaces_override = Some(if min_workspaces == 0 {
            1
        } else {
            min_workspaces
        });
        self
    }

    /// Overrides the minimum workspace pill count (when `None`, tracks
    /// `snapshot.config.workspace_count` clamped to `1..=10`).
    #[must_use]
    pub const fn with_min_workspaces_override(mut self, min_workspaces: Option<u32>) -> Self {
        self.min_workspaces_override = match min_workspaces {
            Some(0) => Some(1),
            other => other,
        };
        self
    }

    /// Attaches a Slice 2 right-zone system indicator hook.
    #[must_use]
    pub fn with_right_indicators(mut self, hook: Option<RightIndicatorsHook>) -> Self {
        self.right_indicators = hook;
        self
    }

    /// Attaches a 5-zone bar widget hook rendering extensions across `Left`, `CenterBegin`,
    /// `Center`, `CenterEnd`, and `Right`.
    #[must_use]
    pub fn with_zone_indicators(mut self, hook: Option<ZoneIndicatorsHook>) -> Self {
        self.zone_indicators = hook;
        self
    }

    /// Attaches a shared [`BarAnchorRegistry`] so laid-out built-in bar controls record their
    /// translated output-local anchor rectangles for popouts and floating tooltips.
    #[must_use]
    pub fn with_bar_anchors(mut self, anchors: Option<Arc<BarAnchorRegistry>>) -> Self {
        self.bar_anchors = anchors;
        self
    }

    /// Returns the attached shared [`BarAnchorRegistry`], if configured.
    #[must_use]
    pub fn bar_anchors(&self) -> Option<&Arc<BarAnchorRegistry>> {
        self.bar_anchors.as_ref()
    }

    /// Configures explicit [`ShellFonts`] used when live-syncing font families via
    /// [`Self::sync_context_with_tx`].
    #[must_use]
    pub fn with_shell_fonts(mut self, fonts: Option<ShellFonts>) -> Self {
        self.explicit_fonts = fonts;
        self
    }

    /// Resolves the active `(sans, mono)` CSS font-family stack from [`Self::look`].
    #[must_use]
    pub fn resolved_font_families(&self) -> (String, String) {
        crate::shell_font_families_for_look(&self.look, self.explicit_fonts.as_ref())
    }

    /// Pushes [`Self::look`]'s resolved `(sans, mono)` font families onto Rune via
    /// [`Tx::set_font_families`].
    pub fn sync_font_families(&self, tx: &mut Tx) {
        let (sans, mono) = self.resolved_font_families();
        tx.set_font_families(sans, mono);
    }

    fn layout(&self) -> BarLayout {
        BarLayout::configured(
            self.effective_edge(),
            self.effective_metrics(),
            self.notch.as_ref(),
            &self.ctx.snapshot.config.bar,
        )
    }

    fn anchor_transform(&self) -> BarAnchorTransform {
        let floating = self.ctx.snapshot.config.bar.floating;
        BarAnchorTransform::new(
            &self.ctx,
            Some(self.layout()),
            self.effective_shadow_bleed_px(floating),
        )
    }

    /// Translates a bar-local `[x, y, width, height]` rectangle into output-local logical
    /// coordinates accounting for bar edge, thickness, floating margins, and shadow bleed.
    #[must_use]
    pub fn translate_local_rect(&self, rect: [f32; 4]) -> Option<LogicalRect> {
        self.anchor_transform().translate_local_rect(rect)
    }

    /// Re-translates all cached panel-local widget rectangles into the attached
    /// [`BarAnchorRegistry`] using the current bar edge, floating margins, metrics, output size,
    /// and shadow bleed.
    pub fn refresh_bar_anchors(&self) {
        let Some(anchors) = &self.bar_anchors else {
            return;
        };
        if self.layout_rects.is_empty() {
            return;
        }
        let transform = self.anchor_transform();
        for (key, local) in &self.layout_rects {
            if let Some(rect) = valid_local_rect(local.to_array()) {
                transform.record(anchors, key, rect);
            }
        }
    }

    fn look_changed(&self, snapshot: &ShellSnapshot) -> bool {
        snapshot.theme.revision != self.last_theme_revision
            || snapshot.decoration.revision != self.last_decoration_revision
            || snapshot.config.scrollbars != self.last_scrollbars
    }

    /// Updates state from a newly pushed [`SurfaceContext`], refreshing the cached [`KylverLook`]
    /// when `theme.revision` or `decoration.revision` changes and re-translating cached built-in
    /// bar widget anchors into any attached [`BarAnchorRegistry`]. Returns `true` to trigger a
    /// Rune frame rebuild.
    pub fn sync_context(&mut self, ctx: &SurfaceContext) -> bool {
        self.sync_context_with_tx(ctx, None)
    }

    fn has_clock_extension(&self, ctx: &SurfaceContext) -> bool {
        if self.zone_indicators.is_none()
            || ctx.snapshot.config.extensions.is_disabled("kylver.clock")
        {
            return false;
        }
        match ctx.snapshot.config.bar.layout.as_ref() {
            Some(layout) => layout.contains("kylver.clock").is_some(),
            None => true,
        }
    }

    fn should_skip_clock_only_redraw(&self, ctx: &SurfaceContext) -> bool {
        if self.panel_id != ctx.panel_id
            || self.visible != ctx.visible
            || self.ctx.output != ctx.output
            || self.ctx.logical_size != ctx.logical_size
            || (self.ctx.scale - ctx.scale).abs() > f32::EPSILON
            || self.ctx.active_popout_owner != ctx.active_popout_owner
        {
            return false;
        }
        let changed = ctx
            .snapshot
            .slices
            .changed_slices(&self.ctx.snapshot.slices);
        if changed.as_slice() != [ServiceSlice::Clock] {
            return false;
        }
        if !ctx.snapshot.config.bar.show_clock || self.has_clock_extension(ctx) {
            return true;
        }
        let prev_clock = &self.ctx.snapshot.clock;
        let next_clock = &ctx.snapshot.clock;
        if self.effective_edge().is_horizontal() {
            prev_clock.date_short == next_clock.date_short
                && prev_clock.time_seconds == next_clock.time_seconds
        } else {
            prev_clock.date_short == next_clock.date_short
                && prev_clock.time_short == next_clock.time_short
        }
    }

    /// Updates state from a newly pushed [`SurfaceContext`] and live-syncs Rune font families
    /// via `tx` whenever theme typography families change.
    pub fn sync_context_with_tx(&mut self, ctx: &SurfaceContext, tx: Option<&mut Tx>) -> bool {
        if self.should_skip_clock_only_redraw(ctx) {
            self.ctx = ctx.clone();
            return false;
        }
        self.panel_id.clone_from(&ctx.panel_id);
        self.visible = ctx.visible;
        let prev_families = self.look.families.clone();
        if self.look_changed(&ctx.snapshot) {
            self.look = crate::look_from_snapshot(&ctx.snapshot);
            self.last_theme_revision = ctx.snapshot.theme.revision;
            self.last_decoration_revision = ctx.snapshot.decoration.revision;
            self.last_scrollbars = ctx.snapshot.config.scrollbars.clone();
            if let Some(tx) = tx
                && self.look.families != prev_families
            {
                self.sync_font_families(tx);
            }
        }
        self.ctx = ctx.clone();
        self.refresh_bar_anchors();
        true
    }

    /// Returns the effective bar thickness (accounting for active display cutout floors).
    #[must_use]
    pub fn effective_thickness(&self) -> f32 {
        self.layout().thickness
    }

    /// Returns the effective outward shadow/glow bleed distance in logical pixels (`0.0` when
    /// `BarBackgroundMode::Transparent` or no bar shadow/glow effect is active).
    #[must_use]
    pub fn effective_shadow_bleed_px(&self, floating: bool) -> f32 {
        let transparent = self.effective_background() == BarBackgroundMode::Transparent;
        self.look.bar_shadow_bleed_px(floating, transparent)
    }

    /// Computes live output-local bar surface geometry from the active bar edge, metrics, notch
    /// floor, configured `floating_margin_x` / `floating_margin_y`, and any active shadow/glow
    /// bleed expansion so shadows and glows render unclipped.
    #[must_use]
    pub fn desired_geometry(&self, output_size: (f32, f32), floating: bool) -> LogicalRect {
        self.layout()
            .surface(
                output_size,
                floating,
                self.effective_shadow_bleed_px(floating),
            )
            .geometry()
    }

    /// Computes the surface-local pointer input region for the status bar so transparent
    /// shadow/glow bleed margins never intercept clicks intended for windows underneath.
    ///
    /// Returns `None` when no shadow/glow bleed padding is active (bar fills 100% of its surface).
    #[must_use]
    pub fn desired_input_region(&self, elements: &[rune::ElementInfo]) -> Option<Vec<LogicalRect>> {
        let floating = self.ctx.snapshot.config.bar.floating;
        let bleed_px = self.effective_shadow_bleed_px(floating);
        layout::input_region(elements, self.visible, bleed_px, || {
            self.layout()
                .surface(self.ctx.output_size(), floating, bleed_px)
                .chrome_rect()
        })
    }

    /// Reserves the visible bar and its outer floating margin, or nothing when hidden.
    #[must_use]
    pub fn desired_exclusive_zone(&self, visible: bool, floating: bool) -> Option<(BarEdge, u32)> {
        visible.then(|| self.layout().exclusive_zone(floating))
    }

    /// Returns the active [`BarEdge`] (explicit override or `config.bar.position`).
    #[must_use]
    pub fn effective_edge(&self) -> BarEdge {
        self.edge_override
            .unwrap_or(self.ctx.snapshot.config.bar.position)
    }

    /// Returns the active [`BarBackgroundMode`] (explicit override or `config.bar.background`).
    #[must_use]
    pub fn effective_background(&self) -> BarBackgroundMode {
        self.background_override
            .unwrap_or(self.ctx.snapshot.config.bar.background)
    }

    /// Computes scaled [`BarMetrics`] from explicit overrides or the active theme tokens and
    /// `bar_height_scale`.
    #[must_use]
    pub fn effective_metrics(&self) -> BarMetrics {
        self.metrics_override
            .unwrap_or_else(|| super::view_metrics(&self.ctx, &self.look))
    }

    /// Returns the effective minimum workspace pill count (explicit override or configured
    /// `snapshot.config.workspace_count`, clamped to `1..=10`).
    #[must_use]
    pub fn effective_min_workspaces(&self) -> u32 {
        match self.min_workspaces_override {
            Some(count) => count,
            None => {
                kylver_services::clamp_workspace_count(self.ctx.snapshot.config.workspace_count)
            }
        }
    }

    /// Returns the dynamic [`PanelGlassSpec`] for `kylver_shell_panel_v1.commit_frame`.
    #[must_use]
    pub fn glass_spec(&self) -> PanelGlassSpec {
        bar_glass_spec(self.effective_background(), &self.look)
    }

    /// Returns `true` when the bar is currently marked visible.
    #[must_use]
    pub const fn is_visible(&self) -> bool {
        self.visible
    }

    /// Returns the last recorded panel-local [`LogicalRect`] for widget `key`, if laid out.
    #[must_use]
    pub fn layout_rect(&self, key: &str) -> Option<LogicalRect> {
        self.layout_rects.get(key).copied()
    }

    // A rebuild can update a label before its ShowTooltip leaves queued_actions.
    // Keep only the latest update until the first drain, then dispatch directly.
    pub(crate) fn defer_tooltip_sync(&mut self, dispatcher: ShellDispatcher) -> ShellDispatcher {
        let pending = Arc::new(Mutex::new(None));
        let slot = Arc::downgrade(&pending);
        self.pending_tooltip_sync = Some(pending);
        ShellDispatcher::new(move |action| {
            if let Some(pending) = slot.upgrade() {
                *pending
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(action);
            } else {
                dispatcher.dispatch(action);
            }
        })
    }

    /// Drains all queued [`ShellAction`]s into `dispatcher`.
    pub fn drain_actions(&mut self, dispatcher: &ShellDispatcher) {
        for action in self.queued_actions.drain(..) {
            dispatcher.dispatch(action);
        }
        let sync = self.pending_tooltip_sync.take().and_then(|pending| {
            pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
        });
        if let Some(sync) = sync {
            dispatcher.dispatch(sync);
        }
    }

    pub(super) fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
        self.ctx.visible = visible;
    }

    /// Handles `bar_command` / `shell_command` IPC actions (`"show"`, `"hide"`, `"toggle"`,
    /// `"cycle-background"`, `"status"`).
    ///
    /// # Errors
    /// Returns a human-readable error message for unknown actions.
    pub fn handle_command(
        &mut self,
        action: &str,
        _args: &[String],
        dispatcher: &ShellDispatcher,
    ) -> Result<serde_json::Value, String> {
        CommandTarget {
            panel_id: &self.panel_id,
            edge: self.effective_edge(),
            background: self.effective_background(),
            visible: &mut self.visible,
            context_visible: Some(&mut self.ctx.visible),
        }
        .handle(action, dispatcher, |next| {
            self.background_override = Some(next)
        })
    }
}

impl StatusBarActionSink for StatusBarState {
    fn emit_action(&mut self, action: ShellAction) {
        self.queued_actions.push(action);
    }

    fn record_layout(&mut self, key: &str, rect: [f32; 4]) {
        let local = LogicalRect::from_array(rect);
        self.layout_rects.insert(key.to_owned(), local);
        if let Some(anchors) = &self.bar_anchors
            && let Some(local) = valid_local_rect(rect)
        {
            self.anchor_transform().record(anchors, key, local);
        }
    }

    fn translated_layout_rect(&self, key: &str) -> Option<LogicalRect> {
        self.layout_rects
            .get(key)
            .copied()
            .and_then(|rect| self.translate_local_rect(rect.to_array()))
    }

    fn handles_bar_anchor_registry(&self) -> bool {
        true
    }
}

/// Rune view function for [`StatusBarState`].
#[must_use]
pub fn status_bar_view(state: &StatusBarState, _cx: &mut Cx<StatusBarState>) -> El {
    let params = RenderBarParams {
        edge: state.effective_edge(),
        background: state.effective_background(),
        metrics: state.effective_metrics(),
        notch: state.notch.as_ref(),
        min_workspaces: state.effective_min_workspaces(),
        right_indicators: state.right_indicators.as_ref(),
        zone_indicators: state.zone_indicators.as_ref(),
        bar_anchors: state.bar_anchors.as_ref(),
        local_rects: None,
        output_local_layout: false,
    }
    .with_cutout(&state.ctx);
    render_status_bar::<StatusBarState>(&state.ctx, &state.look, &params)
}
