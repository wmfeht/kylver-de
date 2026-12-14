//! Kylver-native 5-zone [`StatusBar`] shell component and stateful [`StatusBarState`] runtime.
//!
//! Renders an edge-docked or floating 5-zone status bar over `kylver_shell_v1`:
//! - **Left zone:** Kylver brand/launcher button (`ToggleLauncher(None)`) + interactive workspace
//!   strip (`1..=5` + any higher active/occupied workspace) showing the active workspace's layout
//!   vector icon via [`kylver_kit::icons::resolve_layout_icon`]. Clicking an inactive workspace
//!   dispatches [`ShellAction::SwitchWorkspace`]; clicking the already-active workspace dispatches
//!   [`ShellAction::CycleLayout`].
//! - **Center zone:** Optional truncated active window title chip (`center_begin`) + live wall
//!   clock (`center`) from [`kylver_services::ClockSnapshot`].
//! - **Right zone:** Floating-window indicator badge (when a floating window is focused) and an
//!   extensible hook for Slice 2 / Luau system indicators.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use kylver_kit::fonts::{
    DEFAULT_MONO_FONT_FAMILY, DEFAULT_NERD_FONT_FAMILY, DEFAULT_UI_FONT_FAMILY, ShellFonts,
    apply_shell_fonts_to_runtime, register_shell_fonts_on_runtime,
};
use kylver_kit::icons::{IconName, icon_el, resolve_layout_icon};
use kylver_kit::look::KylverLook;
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::{
    KylverCompositorSnapshot, ScrollbarsConfig, ServiceHub, ServiceSlice, ShellSnapshot,
};
use kylver_shell_core::{
    BarAnchorRegistry, BarEdge, BarSection, BarWidgetAnchor, ComponentHost,
    DEFAULT_LAUNCHER_PANEL_ID, DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH, DisplayCutouts,
    KeyboardMode, LogicalRect, NotchSpec, OutputInfo, PanelDriver, PanelRole, PanelRuntimeError,
    RunePanelComponent, ShellAction, ShellComponent, ShellDispatcher, SurfaceContext, SurfaceLayer,
    SurfacePlacement, SurfaceSpec, bar_chrome_local_rect, compute_bar_bleed_insets,
    expand_bar_rect_with_bleed, translate_bar_rect_to_monitor_with_bleed,
};
use rune::{Cursor, Cx, El, Family, TextStyle, Tx, col, el, row, text};
use serde_json::json;

use crate::bar::chrome::{
    BarBackgroundMode, BarGlyph, BarIconButtonSpec, BarMetrics, BarSlotKind, FiveZoneBarOptions,
    FiveZoneSlots, active_indicator_sides, bar_glass_spec, compose_five_zone_bar,
    cycle_bar_background_mode,
};

/// Canonical fallback surface and IPC identifier for the status bar.
pub const STATUS_BAR_ID: &str = "status-bar";

/// Default logical height of a horizontal top/bottom bar at `base_size = 12.0`.
pub const BAR_HEIGHT: f32 = 30.0;

/// Default minimum number of workspace pills (`1..=5`) always displayed in the workspace strip.
pub const DEFAULT_MIN_WORKSPACES: u32 = kylver_services::DEFAULT_WORKSPACE_COUNT;

/// Reactive [`ServiceSlice`] domains subscribed to by [`StatusBar`] and [`StatusBarState`].
pub const STATUS_BAR_SLICES: [ServiceSlice; 5] = [
    ServiceSlice::Compositor,
    ServiceSlice::Clock,
    ServiceSlice::Theme,
    ServiceSlice::Config,
    ServiceSlice::Capture,
];

/// Extension hook producing additional right-zone system indicator elements (e.g. Slice 2 audio,
/// network, battery, DND, or system tray widgets).
pub type RightIndicatorsHook =
    Arc<dyn Fn(&SurfaceContext, &KylverLook, BarEdge, BarMetrics) -> Vec<El> + Send + Sync>;

/// Extension hook producing zone-scoped bar widget elements for any of the 5 bar zones
/// (`Left`, `CenterBegin`, `Center`, `CenterEnd`, `Right`).
pub type ZoneIndicatorsHook = Arc<
    dyn Fn(&SurfaceContext, &KylverLook, BarEdge, BarMetrics, BarSection) -> Vec<El> + Send + Sync,
>;

/// Returns the canonical per-output status bar panel identifier (`format!("bar:{connector}")`),
/// falling back to [`STATUS_BAR_ID`] when `connector_name` is empty.
#[must_use]
pub fn bar_panel_id(connector_name: &str) -> String {
    let trimmed = connector_name.trim();
    if trimmed.is_empty() {
        STATUS_BAR_ID.to_owned()
    } else {
        format!("bar:{trimmed}")
    }
}

/// Returns a deterministic embedded [`ShellFonts`] configuration that configures Rune's bundled
/// font families without invoking host `fc-match` / `fc-list` subprocesses (ideal for isolated
/// headless tests).
#[must_use]
pub const fn embedded_shell_fonts() -> ShellFonts {
    ShellFonts {
        nerd_family: DEFAULT_NERD_FONT_FAMILY,
        nerd_font_path: None,
        sans: DEFAULT_UI_FONT_FAMILY,
        mono: DEFAULT_MONO_FONT_FAMILY,
    }
}

/// Adapter trait allowing status bar widgets to emit [`ShellAction`]s and report layout anchors
/// identically when hosted inside either [`ComponentHost`] or [`StatusBarState`].
pub trait StatusBarActionSink: 'static {
    /// Queues or immediately dispatches a [`ShellAction`].
    fn emit_action(&mut self, action: ShellAction);

    /// Records the laid-out panel-local rectangle `[x, y, width, height]` of a keyed widget.
    fn record_layout(&mut self, _key: &str, _rect: [f32; 4]) {}

    /// Returns the last translated output-local anchor rectangle for `key`, if recorded.
    fn translated_layout_rect(&self, _key: &str) -> Option<LogicalRect> {
        None
    }

    /// Returns `true` when [`Self::record_layout`] already records translated rectangles into any
    /// attached [`BarAnchorRegistry`].
    fn handles_bar_anchor_registry(&self) -> bool {
        false
    }
}

impl StatusBarActionSink for ComponentHost {
    fn emit_action(&mut self, action: ShellAction) {
        self.dispatch(action);
    }
}

impl StatusBarActionSink for StatusBarState {
    fn emit_action(&mut self, action: ShellAction) {
        self.queued_actions.push(action);
    }

    fn record_layout(&mut self, key: &str, rect: [f32; 4]) {
        self.layout_rects.insert(
            key.to_owned(),
            LogicalRect {
                x: rect[0],
                y: rect[1],
                width: rect[2],
                height: rect[3],
            },
        );
        if let Some(anchors) = &self.bar_anchors
            && let Some(translated) = self.translate_local_rect(rect)
        {
            record_builtin_bar_anchor(
                anchors,
                key,
                translated,
                self.ctx.output_name(),
                self.ctx.output.as_ref().map(|o| o.global_name),
            );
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

/// Normalized workspace pill model rendered in the status bar's left workspace strip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspacePillItem {
    /// 1-based workspace identifier.
    pub id: u32,
    /// Number of windows currently placed on this workspace.
    pub window_count: usize,
    /// `true` when this workspace is currently active on the compositor.
    pub active: bool,
    /// `true` when a window on this workspace requests urgent attention.
    pub urgent: bool,
    /// Active layout identifier for this workspace (used to resolve the active layout icon).
    pub layout_id: String,
}

/// Builds the ordered workspace pill list (`1..=min_workspaces` plus any higher active or occupied
/// workspaces) from `compositor`.
#[must_use]
pub fn build_workspace_slots(
    compositor: &KylverCompositorSnapshot,
    min_workspaces: u32,
) -> Vec<WorkspacePillItem> {
    let floor = min_workspaces.max(1);
    let active_id = compositor
        .active_workspace()
        .map(|ws| ws.id)
        .filter(|&id| id > 0)
        .unwrap_or_else(|| compositor.active_workspace_id());

    let mut slots: BTreeMap<u32, WorkspacePillItem> = BTreeMap::new();
    for id in 1..=floor {
        slots.insert(
            id,
            WorkspacePillItem {
                id,
                window_count: 0,
                active: id == active_id,
                urgent: false,
                layout_id: String::new(),
            },
        );
    }

    for ws in compositor.workspaces() {
        if ws.id == 0 {
            continue;
        }
        let is_active = ws.active || ws.id == active_id;
        if ws.id > floor && !is_active && ws.window_count == 0 && !ws.urgent {
            continue;
        }
        slots.insert(
            ws.id,
            WorkspacePillItem {
                id: ws.id,
                window_count: ws.window_count,
                active: is_active,
                urgent: ws.urgent,
                layout_id: ws.layout_id.clone(),
            },
        );
    }

    // Account for any non-stashed windows reported on workspaces that did not appear in `workspaces`.
    let mut window_counts: BTreeMap<u32, usize> = BTreeMap::new();
    for win in compositor.visible_windows() {
        if win.workspace_id > 0 {
            *window_counts.entry(win.workspace_id).or_insert(0) += 1;
        }
    }
    for (ws_id, count) in window_counts {
        let entry = slots.entry(ws_id).or_insert_with(|| WorkspacePillItem {
            id: ws_id,
            window_count: 0,
            active: ws_id == active_id,
            urgent: false,
            layout_id: String::new(),
        });
        entry.window_count = entry.window_count.max(count);
    }

    if active_id > 0 {
        let active_entry = slots.entry(active_id).or_insert_with(|| WorkspacePillItem {
            id: active_id,
            window_count: 0,
            active: true,
            urgent: false,
            layout_id: String::new(),
        });
        active_entry.active = true;
        if active_entry.layout_id.is_empty() {
            active_entry.layout_id = compositor.active_layout().to_owned();
        }
    }

    slots.into_values().collect()
}

/// Formats a compositor layout plugin identifier (e.g. `"kylver.dwindle"`, `"layout-master"`)
/// into a concise human-readable label (`"dwindle"`, `"master"`).
#[must_use]
pub fn format_layout_label(layout_id: &str) -> String {
    let trimmed = layout_id.trim();
    if trimmed.is_empty() {
        return "tiling".to_owned();
    }
    let short = trimmed.rsplit('.').next().unwrap_or(trimmed);
    let slug = short.strip_prefix("layout-").unwrap_or(short);
    if slug.is_empty() {
        "tiling".to_owned()
    } else {
        slug.to_owned()
    }
}

/// Returns the display title of the focused window (falling back to `app_id`), if any.
#[must_use]
pub fn focused_window_title(compositor: &KylverCompositorSnapshot) -> Option<&str> {
    let win = compositor.focused_window()?;
    let title = win.title.trim();
    if !title.is_empty() {
        return Some(title);
    }
    let app_id = win.app_id.trim();
    if !app_id.is_empty() {
        Some(app_id)
    } else {
        None
    }
}

/// Concrete Rune state owned by [`RunePanelComponent<StatusBarState>`] for a mounted status bar.
pub struct StatusBarState {
    /// Stable panel identifier (e.g. `"bar:DP-1"` or [`STATUS_BAR_ID`]).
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

    /// Translates a bar-local `[x, y, width, height]` rectangle into output-local logical
    /// coordinates accounting for bar edge, thickness, floating margins, and shadow bleed.
    #[must_use]
    pub fn translate_local_rect(&self, rect: [f32; 4]) -> Option<LogicalRect> {
        let edge = self.effective_edge();
        let background = self.effective_background();
        let metrics = self.effective_metrics();
        let transform = BarAnchorTransform::from_context(
            &self.ctx,
            &self.look,
            edge,
            background,
            metrics,
            self.notch.as_ref(),
        );
        transform.translate_local_rect(rect)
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
        let edge = self.effective_edge();
        let background = self.effective_background();
        let metrics = self.effective_metrics();
        let transform = BarAnchorTransform::from_context(
            &self.ctx,
            &self.look,
            edge,
            background,
            metrics,
            self.notch.as_ref(),
        );
        for (key, local) in &self.layout_rects {
            if let Some(translated) = transform.translate_local_rect(local.to_array()) {
                record_builtin_bar_anchor(
                    anchors,
                    key,
                    translated,
                    transform.monitor_name.as_deref(),
                    transform.monitor_global_id,
                );
            }
        }
    }

    /// Updates state from a newly pushed [`SurfaceContext`], refreshing the cached [`KylverLook`]
    /// when `theme.revision` or `decoration.revision` changes and re-translating cached built-in
    /// bar widget anchors into any attached [`BarAnchorRegistry`]. Returns `true` to trigger a
    /// Rune frame rebuild.
    pub fn sync_context(&mut self, ctx: &SurfaceContext) -> bool {
        self.sync_context_with_tx(ctx, None)
    }

    /// Updates state from a newly pushed [`SurfaceContext`] and live-syncs Rune font families
    /// via `tx` whenever theme typography families change.
    pub fn sync_context_with_tx(&mut self, ctx: &SurfaceContext, tx: Option<&mut Tx>) -> bool {
        self.panel_id.clone_from(&ctx.panel_id);
        self.visible = ctx.visible;
        let prev_families = self.look.families.clone();
        if ctx.snapshot.theme.revision != self.last_theme_revision
            || ctx.snapshot.decoration.revision != self.last_decoration_revision
            || ctx.snapshot.config.scrollbars != self.last_scrollbars
        {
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
        let edge = self.effective_edge();
        let metrics = self.effective_metrics();
        let base_thickness = metrics.bar_thickness(edge);
        if self.ctx.snapshot.config.bar.display_cutouts_enabled {
            self.notch.as_ref().map_or(base_thickness, |n| {
                n.effective_bar_size(edge, base_thickness)
            })
        } else {
            base_thickness
        }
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
        let edge = self.effective_edge();
        let thickness = self.effective_thickness();
        let fx = self.ctx.snapshot.config.bar.floating_margin_x;
        let fy = self.ctx.snapshot.config.bar.floating_margin_y;
        let placement = SurfacePlacement::Bar {
            edge,
            thickness: thickness.max(1.0),
            floating_margin_x: fx,
            floating_margin_y: fy,
        };
        let base_rect = placement.resolve_rect(output_size, floating);
        let bleed_px = self.effective_shadow_bleed_px(floating);
        if bleed_px <= 0.0 {
            return base_rect;
        }
        let insets =
            compute_bar_bleed_insets(edge, output_size, floating.then_some((fx, fy)), bleed_px);
        expand_bar_rect_with_bleed(edge, base_rect, output_size, insets)
    }

    /// Computes the surface-local pointer input region for the status bar so transparent
    /// shadow/glow bleed margins never intercept clicks intended for windows underneath.
    ///
    /// Returns `None` when no shadow/glow bleed padding is active (bar fills 100% of its surface).
    #[must_use]
    pub fn desired_input_region(&self, elements: &[rune::ElementInfo]) -> Option<Vec<LogicalRect>> {
        let floating = self.ctx.snapshot.config.bar.floating;
        let bleed_px = self.effective_shadow_bleed_px(floating);
        if bleed_px <= 0.0 {
            return None;
        }
        if !self.visible {
            return Some(Vec::new());
        }
        if let Some(bar_rect) = elements
            .iter()
            .find(|el| !el.exiting && el.key.as_deref() == Some("status-bar-root"))
            .map(|el| LogicalRect::from_array(el.rect))
            .filter(|r| {
                r.x.is_finite()
                    && r.y.is_finite()
                    && r.width.is_finite()
                    && r.height.is_finite()
                    && r.width > 0.0
                    && r.height > 0.0
            })
        {
            return Some(vec![bar_rect]);
        }
        let edge = self.effective_edge();
        let thickness = self.effective_thickness();
        let output_size = self.ctx.output_size();
        let fx = self.ctx.snapshot.config.bar.floating_margin_x;
        let fy = self.ctx.snapshot.config.bar.floating_margin_y;
        let base_rect = SurfacePlacement::Bar {
            edge,
            thickness: thickness.max(1.0),
            floating_margin_x: fx,
            floating_margin_y: fy,
        }
        .resolve_rect(output_size, floating);
        let insets =
            compute_bar_bleed_insets(edge, output_size, floating.then_some((fx, fy)), bleed_px);
        Some(vec![bar_chrome_local_rect(
            edge,
            base_rect,
            output_size,
            insets,
        )])
    }

    /// Computes the live exclusive zone reservation `(edge, thickness_px)`, returning `None` when
    /// hidden or floating.
    #[must_use]
    pub fn desired_exclusive_zone(&self, visible: bool, floating: bool) -> Option<(BarEdge, u32)> {
        if !visible || floating {
            return None;
        }
        let edge = self.effective_edge();
        let metrics = self.effective_metrics();
        let base_thickness = metrics.bar_thickness(edge);
        let thickness = if self.ctx.snapshot.config.bar.display_cutouts_enabled {
            self.notch.as_ref().map_or(base_thickness, |n| {
                n.effective_bar_size(edge, base_thickness)
            })
        } else {
            base_thickness
        };
        let zone_px = if thickness.is_finite() && thickness > 0.0 {
            thickness.ceil() as u32
        } else {
            30
        };
        Some((edge, zone_px))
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
        if let Some(metrics) = self.metrics_override {
            return metrics;
        }
        let mut metrics = BarMetrics::from_look(&self.look)
            .with_height_scale(self.ctx.snapshot.config.bar.bar_height_scale);
        metrics.corner_radius = self.look.round(4.0).min(8.0);
        metrics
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

    /// Drains all queued [`ShellAction`]s into `dispatcher`.
    pub fn drain_actions(&mut self, dispatcher: &ShellDispatcher) {
        for action in self.queued_actions.drain(..) {
            dispatcher.dispatch(action);
        }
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
        match action.trim().to_ascii_lowercase().as_str() {
            "show" => {
                self.visible = true;
                self.ctx.visible = true;
                dispatcher.dispatch(ShellAction::ShowPanel(self.panel_id.clone()));
                Ok(json!({ "panel_id": self.panel_id, "visible": true }))
            }
            "hide" => {
                self.visible = false;
                self.ctx.visible = false;
                dispatcher.dispatch(ShellAction::HidePanel(self.panel_id.clone()));
                Ok(json!({ "panel_id": self.panel_id, "visible": false }))
            }
            "toggle" => {
                self.visible = !self.visible;
                self.ctx.visible = self.visible;
                dispatcher.dispatch(ShellAction::TogglePanel(self.panel_id.clone()));
                Ok(json!({ "panel_id": self.panel_id, "visible": self.visible }))
            }
            "cycle-background" => {
                let next = cycle_bar_background_mode(self.effective_background());
                self.background_override = Some(next);
                Ok(json!({
                    "panel_id": self.panel_id,
                    "background": next,
                }))
            }
            "status" => Ok(json!({
                "panel_id": self.panel_id,
                "visible": self.visible,
                "edge": self.effective_edge(),
                "background": self.effective_background(),
            })),
            other => Err(format!(
                "status bar `{}` does not handle command `{other}`",
                self.panel_id
            )),
        }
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
    };
    render_status_bar::<StatusBarState>(&state.ctx, &state.look, &params)
}

/// Configurable Kylver 5-zone status bar implementing [`ShellComponent`].
///
/// Can be mounted directly via [`kylver_shell_core::ComponentPanelDriver`] or converted into a
/// font-registered, dynamic-glass [`RunePanelComponent<StatusBarState>`] via
/// [`StatusBar::into_rune_component`] / [`StatusBar::into_driver`].
pub struct StatusBar {
    panel_id: String,
    edge: BarEdge,
    edge_overridden: bool,
    background: BarBackgroundMode,
    background_overridden: bool,
    metrics: BarMetrics,
    metrics_overridden: bool,
    notch: Option<NotchSpec>,
    min_workspaces: u32,
    min_workspaces_overridden: bool,
    visible: bool,
    right_indicators: Option<RightIndicatorsHook>,
    zone_indicators: Option<ZoneIndicatorsHook>,
    bar_anchors: Option<Arc<BarAnchorRegistry>>,
    local_rects: Arc<Mutex<HashMap<String, LogicalRect>>>,
    explicit_fonts: Option<ShellFonts>,
}

impl std::fmt::Debug for StatusBar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StatusBar")
            .field("panel_id", &self.panel_id)
            .field("edge", &self.edge)
            .field("background", &self.background)
            .field("metrics", &self.metrics)
            .field("notch", &self.notch)
            .field("min_workspaces", &self.min_workspaces)
            .field("visible", &self.visible)
            .finish_non_exhaustive()
    }
}

impl Default for StatusBar {
    fn default() -> Self {
        Self::new()
    }
}

impl StatusBar {
    /// Creates a new top-edge [`StatusBar`] with `panel_id = STATUS_BAR_ID`, `1..=5` workspace
    /// slots, and default `base_size = 12.0` (`30px`) metrics.
    #[must_use]
    pub fn new() -> Self {
        Self {
            panel_id: STATUS_BAR_ID.to_owned(),
            edge: BarEdge::Top,
            edge_overridden: false,
            background: BarBackgroundMode::Opaque,
            background_overridden: false,
            metrics: BarMetrics::default(),
            metrics_overridden: false,
            notch: None,
            min_workspaces: DEFAULT_MIN_WORKSPACES,
            min_workspaces_overridden: false,
            visible: true,
            right_indicators: None,
            zone_indicators: None,
            bar_anchors: None,
            local_rects: Arc::new(Mutex::new(HashMap::new())),
            explicit_fonts: None,
        }
    }

    /// Creates a per-output [`StatusBar`] with `panel_id = format!("bar:{}", output.connector_name)`.
    #[must_use]
    pub fn for_output(output: &OutputInfo) -> Self {
        Self::new().with_panel_id(bar_panel_id(&output.connector_name))
    }

    /// Sets the stable panel identifier.
    #[must_use]
    pub fn with_panel_id(mut self, panel_id: impl Into<String>) -> Self {
        self.panel_id = panel_id.into();
        self
    }

    /// Configures an explicit screen edge (`Top`, `Bottom`, `Left`, `Right`).
    #[must_use]
    pub const fn with_edge(mut self, edge: BarEdge) -> Self {
        self.edge = edge;
        self.edge_overridden = true;
        self
    }

    /// Configures an explicit [`BarBackgroundMode`] (`Opaque`, `Glassy`, `Transparent`).
    #[must_use]
    pub const fn with_background(mut self, background: BarBackgroundMode) -> Self {
        self.background = background;
        self.background_overridden = true;
        self
    }

    /// Configures scaled [`BarMetrics`].
    #[must_use]
    pub const fn with_metrics(mut self, metrics: BarMetrics) -> Self {
        self.metrics = metrics;
        self.metrics_overridden = true;
        self
    }

    /// Configures hardware display cutout / notch avoidance from `notch`.
    #[must_use]
    pub fn with_notch(mut self, notch: Option<NotchSpec>) -> Self {
        self.notch = notch;
        self
    }

    /// Sets an explicit minimum workspace slot count override (`>= 1`).
    ///
    /// When unset (the default), [`StatusBar`] tracks `snapshot.config.workspace_count` live.
    #[must_use]
    pub const fn with_min_workspaces(mut self, min_workspaces: u32) -> Self {
        self.min_workspaces = if min_workspaces == 0 {
            1
        } else {
            min_workspaces
        };
        self.min_workspaces_overridden = true;
        self
    }

    /// Attaches a Slice 2 right-zone system indicator hook.
    #[must_use]
    pub fn with_right_indicators(mut self, hook: RightIndicatorsHook) -> Self {
        self.right_indicators = Some(hook);
        self
    }

    /// Attaches a 5-zone bar widget hook rendering Luau extensions across all 5 bar zones.
    #[must_use]
    pub fn with_zone_indicators(mut self, hook: ZoneIndicatorsHook) -> Self {
        self.zone_indicators = Some(hook);
        self
    }

    /// Attaches a shared [`BarAnchorRegistry`] so built-in status bar controls record their
    /// translated output-local anchor rectangles for anchored popouts and floating tooltips.
    #[must_use]
    pub fn with_bar_anchors(mut self, anchors: Arc<BarAnchorRegistry>) -> Self {
        self.bar_anchors = Some(anchors);
        self
    }

    /// Configures explicit [`ShellFonts`] applied via [`apply_shell_fonts_to_runtime`] instead of
    /// querying host system fonts (useful for deterministic headless tests).
    #[must_use]
    pub fn with_shell_fonts(mut self, fonts: ShellFonts) -> Self {
        self.explicit_fonts = Some(fonts);
        self
    }

    /// Returns this bar's configured panel identifier.
    #[must_use]
    pub fn panel_id(&self) -> &str {
        &self.panel_id
    }

    /// Builds a [`SurfaceSpec`] incorporating the configured edge, metrics, notch floor, and
    /// [`PanelGlassSpec`].
    #[must_use]
    pub fn build_spec(&self, look: &KylverLook) -> SurfaceSpec {
        let base_thickness = self.metrics.bar_thickness(self.edge);
        let thickness = self.notch.as_ref().map_or(base_thickness, |spec| {
            spec.effective_bar_size(self.edge, base_thickness)
        });
        let glass = bar_glass_spec(self.background, look);
        let mut spec = SurfaceSpec::bar(self.panel_id.clone(), self.edge, thickness);
        spec.role = PanelRole::Bar;
        spec.layer = SurfaceLayer::Bar;
        spec.keyboard_mode = KeyboardMode::None;
        spec.initially_visible = self.visible;
        spec.glass_blur_px = glass.blur_px;
        spec.glass_opacity_u8 = glass.opacity_u8;
        spec.placement = SurfacePlacement::Bar {
            edge: self.edge,
            thickness: thickness.max(1.0),
            floating_margin_x: 10.0,
            floating_margin_y: 6.0,
        };
        spec
    }

    /// Converts this [`StatusBar`] into a concrete CPU-only [`RunePanelComponent<StatusBarState>`]
    /// with shell fonts registered on its [`rune::Runtime`] and dynamic [`PanelGlassSpec`]
    /// emission.
    ///
    /// # Errors
    /// Returns [`PanelRuntimeError`] if creating the backing `memfd` ring fails.
    pub fn into_rune_component(
        self,
        initial_ctx: SurfaceContext,
    ) -> Result<RunePanelComponent<StatusBarState>, PanelRuntimeError> {
        let look = crate::look_from_snapshot(&initial_ctx.snapshot);
        let effective_edge = if self.edge_overridden {
            self.edge
        } else {
            initial_ctx.snapshot.config.bar.position
        };
        let effective_bg = if self.background_overridden {
            self.background
        } else {
            initial_ctx.snapshot.config.bar.background
        };
        let metrics = if self.metrics_overridden {
            self.metrics
        } else {
            BarMetrics::from_look(&look)
                .with_height_scale(initial_ctx.snapshot.config.bar.bar_height_scale)
        };
        let base_thickness = metrics.bar_thickness(effective_edge);
        let thickness = if initial_ctx.snapshot.config.bar.display_cutouts_enabled {
            self.notch.as_ref().map_or(base_thickness, |n| {
                n.effective_bar_size(effective_edge, base_thickness)
            })
        } else {
            base_thickness
        };
        let glass = bar_glass_spec(effective_bg, &look);
        let mut spec = SurfaceSpec::bar(self.panel_id.clone(), effective_edge, thickness);
        spec.role = PanelRole::Bar;
        spec.layer = SurfaceLayer::Bar;
        spec.keyboard_mode = KeyboardMode::None;
        spec.initially_visible = self.visible;
        spec.glass_blur_px = glass.blur_px;
        spec.glass_opacity_u8 = glass.opacity_u8;
        spec.placement = SurfacePlacement::Bar {
            edge: effective_edge,
            thickness: thickness.max(1.0),
            floating_margin_x: initial_ctx.snapshot.config.bar.floating_margin_x,
            floating_margin_y: initial_ctx.snapshot.config.bar.floating_margin_y,
        };

        let logical_size = initial_ctx.logical_size;
        let scale = initial_ctx.scale;
        let families = look.families.clone();

        let state = StatusBarState::new(initial_ctx)
            .with_edge_override(self.edge_overridden.then_some(self.edge))
            .with_background_override(self.background_overridden.then_some(self.background))
            .with_metrics_override(self.metrics_overridden.then_some(self.metrics))
            .with_notch(self.notch)
            .with_min_workspaces_override(
                self.min_workspaces_overridden
                    .then_some(self.min_workspaces),
            )
            .with_right_indicators(self.right_indicators)
            .with_zone_indicators(self.zone_indicators)
            .with_bar_anchors(self.bar_anchors)
            .with_shell_fonts(self.explicit_fonts.clone());

        let mut component = RunePanelComponent::new(spec, state, status_bar_view)?
            .with_interested_slices(&STATUS_BAR_SLICES)
            .with_on_snapshot_tx(|s, ctx, tx| s.sync_context_with_tx(ctx, Some(tx)))
            .with_glass_fn(|s, _spec| s.glass_spec())
            .with_geometry_fn(|s, _spec, output_size, floating| {
                s.desired_geometry(output_size, floating)
            })
            .with_exclusive_zone_fn(|s, _spec, visible, floating| {
                s.desired_exclusive_zone(visible, floating)
            })
            .with_input_region_fn(|s, _spec, elements| s.desired_input_region(elements))
            .with_on_show(|s| {
                s.visible = true;
                s.ctx.visible = true;
            })
            .with_on_hide(|s| {
                s.visible = false;
                s.ctx.visible = false;
            })
            .with_on_command(|s, action, args, disp| s.handle_command(action, args, disp))
            .with_on_action_drain(|s, disp| s.drain_actions(disp));

        if logical_size.0.is_finite()
            && logical_size.0 >= 1.0
            && logical_size.1.is_finite()
            && logical_size.1 >= 1.0
        {
            component.set_viewport(logical_size, scale);
        }

        let rt = component.cpu_runtime_mut().runtime_mut();
        match self.explicit_fonts {
            Some(fonts) => apply_shell_fonts_to_runtime(rt, &fonts, Some(&families)),
            None => {
                let _ = register_shell_fonts_on_runtime(rt, Some(&families));
            }
        }

        Ok(component)
    }

    /// Converts this [`StatusBar`] into a boxed [`PanelDriver`] ready for
    /// [`kylver_shell_core::ShellHost`].
    ///
    /// # Errors
    /// Returns [`PanelRuntimeError`] if creating the backing `memfd` ring fails.
    pub fn into_driver(
        self,
        initial_ctx: SurfaceContext,
    ) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> {
        Ok(Box::new(self.into_rune_component(initial_ctx)?))
    }
}

impl ShellComponent for StatusBar {
    fn spec(&self) -> SurfaceSpec {
        let look = KylverLook::default();
        self.build_spec(&look)
    }

    fn interested_slices(&self) -> &'static [ServiceSlice] {
        &STATUS_BAR_SLICES
    }

    fn glass_spec(&self, ctx: &SurfaceContext) -> PanelGlassSpec {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        let background = if self.background_overridden {
            self.background
        } else {
            ctx.snapshot.config.bar.background
        };
        bar_glass_spec(background, &look)
    }

    fn font_families(&self, ctx: &SurfaceContext) -> Option<(String, String)> {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        Some(crate::shell_font_families_for_look(
            &look,
            self.explicit_fonts.as_ref(),
        ))
    }

    fn view(&self, ctx: &SurfaceContext, _cx: &mut Cx<ComponentHost>) -> El {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        let edge = if self.edge_overridden {
            self.edge
        } else {
            ctx.snapshot.config.bar.position
        };
        let background = if self.background_overridden {
            self.background
        } else {
            ctx.snapshot.config.bar.background
        };
        let metrics = if self.metrics_overridden {
            self.metrics
        } else {
            let mut derived = BarMetrics::from_look(&look)
                .with_height_scale(ctx.snapshot.config.bar.bar_height_scale);
            derived.corner_radius = look.round(4.0).min(8.0);
            derived
        };
        if let Some(anchors) = &self.bar_anchors {
            let transform = BarAnchorTransform::from_context(
                ctx,
                &look,
                edge,
                background,
                metrics,
                self.notch.as_ref(),
            );
            let guard = self
                .local_rects
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (key, local) in guard.iter() {
                let translated = transform.translate_local_logical_rect(*local);
                record_builtin_bar_anchor(
                    anchors,
                    key,
                    translated,
                    transform.monitor_name.as_deref(),
                    transform.monitor_global_id,
                );
            }
        }
        let min_workspaces = if self.min_workspaces_overridden {
            self.min_workspaces
        } else {
            kylver_services::clamp_workspace_count(ctx.snapshot.config.workspace_count)
        };
        let params = RenderBarParams {
            edge,
            background,
            metrics,
            notch: self.notch.as_ref(),
            min_workspaces,
            right_indicators: self.right_indicators.as_ref(),
            zone_indicators: self.zone_indicators.as_ref(),
            bar_anchors: self.bar_anchors.as_ref(),
            local_rects: Some(&self.local_rects),
        };
        render_status_bar::<ComponentHost>(ctx, &look, &params)
    }

    fn on_show(&mut self) {
        self.visible = true;
    }

    fn on_hide(&mut self) {
        self.visible = false;
    }

    fn has_custom_input_region(&self) -> bool {
        true
    }

    fn input_region(
        &self,
        ctx: &SurfaceContext,
        elements: &[rune::ElementInfo],
    ) -> Option<Vec<LogicalRect>> {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        let floating = ctx.snapshot.config.bar.floating;
        let background = if self.background_overridden {
            self.background
        } else {
            ctx.snapshot.config.bar.background
        };
        let bleed_px =
            look.bar_shadow_bleed_px(floating, background == BarBackgroundMode::Transparent);
        if bleed_px <= 0.0 {
            return None;
        }
        if !ctx.visible {
            return Some(Vec::new());
        }
        if let Some(bar_rect) = elements
            .iter()
            .find(|el| !el.exiting && el.key.as_deref() == Some("status-bar-root"))
            .map(|el| LogicalRect::from_array(el.rect))
            .filter(|r| {
                r.x.is_finite()
                    && r.y.is_finite()
                    && r.width.is_finite()
                    && r.height.is_finite()
                    && r.width > 0.0
                    && r.height > 0.0
            })
        {
            return Some(vec![bar_rect]);
        }
        let edge = if self.edge_overridden {
            self.edge
        } else {
            ctx.snapshot.config.bar.position
        };
        let metrics = if self.metrics_overridden {
            self.metrics
        } else {
            BarMetrics::from_look(&look).with_height_scale(ctx.snapshot.config.bar.bar_height_scale)
        };
        let base_thickness = metrics.bar_thickness(edge);
        let thickness = if ctx.snapshot.config.bar.display_cutouts_enabled {
            self.notch.as_ref().map_or(base_thickness, |n| {
                n.effective_bar_size(edge, base_thickness)
            })
        } else {
            base_thickness
        };
        let output_size = ctx.output_size();
        let fx = ctx.snapshot.config.bar.floating_margin_x;
        let fy = ctx.snapshot.config.bar.floating_margin_y;
        let base_rect = SurfacePlacement::Bar {
            edge,
            thickness: thickness.max(1.0),
            floating_margin_x: fx,
            floating_margin_y: fy,
        }
        .resolve_rect(output_size, floating);
        let insets =
            compute_bar_bleed_insets(edge, output_size, floating.then_some((fx, fy)), bleed_px);
        Some(vec![bar_chrome_local_rect(
            edge,
            base_rect,
            output_size,
            insets,
        )])
    }

    fn desired_geometry(
        &self,
        ctx: &SurfaceContext,
        output_size: (f32, f32),
        floating: bool,
    ) -> Option<LogicalRect> {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        let edge = if self.edge_overridden {
            self.edge
        } else {
            ctx.snapshot.config.bar.position
        };
        let background = if self.background_overridden {
            self.background
        } else {
            ctx.snapshot.config.bar.background
        };
        let metrics = if self.metrics_overridden {
            self.metrics
        } else {
            BarMetrics::from_look(&look).with_height_scale(ctx.snapshot.config.bar.bar_height_scale)
        };
        let base_thickness = metrics.bar_thickness(edge);
        let thickness = if ctx.snapshot.config.bar.display_cutouts_enabled {
            self.notch.as_ref().map_or(base_thickness, |n| {
                n.effective_bar_size(edge, base_thickness)
            })
        } else {
            base_thickness
        };
        let fx = ctx.snapshot.config.bar.floating_margin_x;
        let fy = ctx.snapshot.config.bar.floating_margin_y;
        let base_rect = SurfacePlacement::Bar {
            edge,
            thickness: thickness.max(1.0),
            floating_margin_x: fx,
            floating_margin_y: fy,
        }
        .resolve_rect(output_size, floating);
        let bleed_px =
            look.bar_shadow_bleed_px(floating, background == BarBackgroundMode::Transparent);
        if bleed_px <= 0.0 {
            return Some(base_rect);
        }
        let insets =
            compute_bar_bleed_insets(edge, output_size, floating.then_some((fx, fy)), bleed_px);
        Some(expand_bar_rect_with_bleed(
            edge,
            base_rect,
            output_size,
            insets,
        ))
    }

    fn desired_exclusive_zone(
        &self,
        ctx: &SurfaceContext,
        visible: bool,
        floating: bool,
    ) -> Option<Option<(BarEdge, u32)>> {
        if !visible || floating {
            return Some(None);
        }
        let look = crate::look_from_snapshot(&ctx.snapshot);
        let edge = if self.edge_overridden {
            self.edge
        } else {
            ctx.snapshot.config.bar.position
        };
        let metrics = if self.metrics_overridden {
            self.metrics
        } else {
            BarMetrics::from_look(&look).with_height_scale(ctx.snapshot.config.bar.bar_height_scale)
        };
        let base_thickness = metrics.bar_thickness(edge);
        let thickness = if ctx.snapshot.config.bar.display_cutouts_enabled {
            self.notch.as_ref().map_or(base_thickness, |n| {
                n.effective_bar_size(edge, base_thickness)
            })
        } else {
            base_thickness
        };
        let zone_px = if thickness.is_finite() && thickness > 0.0 {
            thickness.ceil() as u32
        } else {
            30
        };
        Some(Some((edge, zone_px)))
    }

    fn on_command(
        &mut self,
        action: &str,
        _args: &[String],
        dispatcher: &ShellDispatcher,
    ) -> Result<serde_json::Value, String> {
        match action.trim().to_ascii_lowercase().as_str() {
            "show" => {
                self.visible = true;
                dispatcher.dispatch(ShellAction::ShowPanel(self.panel_id.clone()));
                Ok(json!({ "panel_id": self.panel_id, "visible": true }))
            }
            "hide" => {
                self.visible = false;
                dispatcher.dispatch(ShellAction::HidePanel(self.panel_id.clone()));
                Ok(json!({ "panel_id": self.panel_id, "visible": false }))
            }
            "toggle" => {
                self.visible = !self.visible;
                dispatcher.dispatch(ShellAction::TogglePanel(self.panel_id.clone()));
                Ok(json!({ "panel_id": self.panel_id, "visible": self.visible }))
            }
            "cycle-background" => {
                self.background = cycle_bar_background_mode(self.background);
                self.background_overridden = true;
                Ok(json!({
                    "panel_id": self.panel_id,
                    "background": self.background,
                }))
            }
            "status" => Ok(json!({
                "panel_id": self.panel_id,
                "visible": self.visible,
                "edge": self.edge,
                "background": self.background,
            })),
            other => Err(format!(
                "status bar `{}` does not handle command `{other}`",
                self.panel_id
            )),
        }
    }
}

/// Creates a per-output status bar [`PanelDriver`] for `output`, resolving any matching hardware
/// [`NotchSpec`] from `cutouts` and initial theme/config from `initial_snapshot`.
///
/// # Errors
/// Returns [`PanelRuntimeError`] if creating the panel's `memfd` ring fails.
pub fn status_bar_driver(
    output: &OutputInfo,
    dispatcher: ShellDispatcher,
    initial_snapshot: Option<Arc<ShellSnapshot>>,
    cutouts: Option<&DisplayCutouts>,
) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> {
    status_bar_driver_with_indicators(output, dispatcher, initial_snapshot, cutouts, None)
}

/// Builds a [`PanelDriver`] for a per-output status bar with an optional right-zone indicators
/// hook (e.g. [`crate::LuauBarExtensions::right_indicators_hook`]).
///
/// # Errors
/// Returns [`PanelRuntimeError`] if creating the panel's `memfd` ring fails.
pub fn status_bar_driver_with_indicators(
    output: &OutputInfo,
    dispatcher: ShellDispatcher,
    initial_snapshot: Option<Arc<ShellSnapshot>>,
    cutouts: Option<&DisplayCutouts>,
    right_indicators: Option<RightIndicatorsHook>,
) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> {
    status_bar_driver_inner(
        output,
        dispatcher,
        initial_snapshot,
        cutouts,
        right_indicators,
        None,
        None,
    )
}

/// Builds a [`PanelDriver`] for a per-output status bar with an optional 5-zone indicators hook
/// (e.g. [`crate::LuauBarExtensions::zone_indicators_hook`]).
///
/// # Errors
/// Returns [`PanelRuntimeError`] if creating the panel's `memfd` ring fails.
pub fn status_bar_driver_with_zone_indicators(
    output: &OutputInfo,
    dispatcher: ShellDispatcher,
    initial_snapshot: Option<Arc<ShellSnapshot>>,
    cutouts: Option<&DisplayCutouts>,
    zone_indicators: Option<ZoneIndicatorsHook>,
) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> {
    status_bar_driver_with_zone_indicators_and_anchors(
        output,
        dispatcher,
        initial_snapshot,
        cutouts,
        zone_indicators,
        None,
    )
}

/// Builds a [`PanelDriver`] for a per-output status bar with an optional 5-zone indicators hook
/// and shared [`BarAnchorRegistry`] for real built-in bar widget anchor capture.
///
/// # Errors
/// Returns [`PanelRuntimeError`] if creating the panel's `memfd` ring fails.
pub fn status_bar_driver_with_zone_indicators_and_anchors(
    output: &OutputInfo,
    dispatcher: ShellDispatcher,
    initial_snapshot: Option<Arc<ShellSnapshot>>,
    cutouts: Option<&DisplayCutouts>,
    zone_indicators: Option<ZoneIndicatorsHook>,
    bar_anchors: Option<Arc<BarAnchorRegistry>>,
) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> {
    status_bar_driver_inner(
        output,
        dispatcher,
        initial_snapshot,
        cutouts,
        None,
        zone_indicators,
        bar_anchors,
    )
}

fn status_bar_driver_inner(
    output: &OutputInfo,
    _dispatcher: ShellDispatcher,
    initial_snapshot: Option<Arc<ShellSnapshot>>,
    cutouts: Option<&DisplayCutouts>,
    right_indicators: Option<RightIndicatorsHook>,
    zone_indicators: Option<ZoneIndicatorsHook>,
    bar_anchors: Option<Arc<BarAnchorRegistry>>,
) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> {
    let snapshot = initial_snapshot.unwrap_or_else(|| Arc::new(ServiceHub::offline().snapshot()));
    let notch = cutouts.and_then(|c| c.get(&output.connector_name)).cloned();
    let look = crate::look_from_snapshot(&snapshot);
    let edge = snapshot.config.bar.position;
    let metrics =
        BarMetrics::from_look(&look).with_height_scale(snapshot.config.bar.bar_height_scale);
    let thickness = if snapshot.config.bar.display_cutouts_enabled {
        notch.as_ref().map_or_else(
            || metrics.bar_thickness(edge),
            |n| n.effective_bar_size(edge, metrics.bar_thickness(edge)),
        )
    } else {
        metrics.bar_thickness(edge)
    };
    let logical_size = if edge.is_horizontal() {
        (output.logical_width.max(1.0), thickness.max(1.0))
    } else {
        (thickness.max(1.0), output.logical_height.max(1.0))
    };

    let panel_id = bar_panel_id(&output.connector_name);
    let ctx = SurfaceContext::new(
        panel_id,
        snapshot,
        Some(output.clone()),
        logical_size,
        output.scale,
        true,
    );

    let mut bar = StatusBar::for_output(output).with_notch(notch);
    if let Some(hook) = right_indicators {
        bar = bar.with_right_indicators(hook);
    }
    if let Some(hook) = zone_indicators {
        bar = bar.with_zone_indicators(hook);
    }
    if let Some(anchors) = bar_anchors {
        bar = bar.with_bar_anchors(anchors);
    }
    bar.into_driver(ctx)
}

/// Builds a [`kylver_shell_core::BarDriverFactory`]-compatible closure wired to `hub` and
/// `cutouts` for [`kylver_shell_core::ShellHost::with_bar_factory`].
pub fn status_bar_factory(
    hub: ServiceHub,
    cutouts: DisplayCutouts,
) -> impl Fn(&OutputInfo, ShellDispatcher) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> + 'static
{
    status_bar_factory_with_indicators(hub, cutouts, None)
}

/// Builds a [`kylver_shell_core::BarDriverFactory`]-compatible closure wired to `hub`, `cutouts`,
/// and an optional [`RightIndicatorsHook`] (such as [`crate::LuauBarExtensions::right_indicators_hook`]).
pub fn status_bar_factory_with_indicators(
    hub: ServiceHub,
    cutouts: DisplayCutouts,
    right_indicators: Option<RightIndicatorsHook>,
) -> impl Fn(&OutputInfo, ShellDispatcher) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> + 'static
{
    move |output, dispatcher| {
        let snapshot = Arc::new(hub.snapshot());
        status_bar_driver_with_indicators(
            output,
            dispatcher,
            Some(snapshot),
            Some(&cutouts),
            right_indicators.clone(),
        )
    }
}

/// Builds a [`kylver_shell_core::BarDriverFactory`]-compatible closure wired to `hub`, `cutouts`,
/// and an optional 5-zone [`ZoneIndicatorsHook`] (such as
/// [`crate::LuauBarExtensions::zone_indicators_hook`]).
pub fn status_bar_factory_with_zone_indicators(
    hub: ServiceHub,
    cutouts: DisplayCutouts,
    zone_indicators: Option<ZoneIndicatorsHook>,
) -> impl Fn(&OutputInfo, ShellDispatcher) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> + 'static
{
    status_bar_factory_with_zone_indicators_and_anchors(hub, cutouts, zone_indicators, None)
}

/// Builds a [`kylver_shell_core::BarDriverFactory`]-compatible closure wired to `hub`, `cutouts`,
/// an optional 5-zone [`ZoneIndicatorsHook`], and a shared [`BarAnchorRegistry`] capturing
/// built-in status bar widget anchors.
pub fn status_bar_factory_with_zone_indicators_and_anchors(
    hub: ServiceHub,
    cutouts: DisplayCutouts,
    zone_indicators: Option<ZoneIndicatorsHook>,
    bar_anchors: Option<Arc<BarAnchorRegistry>>,
) -> impl Fn(&OutputInfo, ShellDispatcher) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> + 'static
{
    move |output, dispatcher| {
        let snapshot = Arc::new(hub.snapshot());
        status_bar_driver_with_zone_indicators_and_anchors(
            output,
            dispatcher,
            Some(snapshot),
            Some(&cutouts),
            zone_indicators.clone(),
            bar_anchors.clone(),
        )
    }
}

// ============================================================================
// Shared Generic 5-Zone Status Bar Renderer
// ============================================================================

struct RenderBarParams<'a> {
    edge: BarEdge,
    background: BarBackgroundMode,
    metrics: BarMetrics,
    notch: Option<&'a NotchSpec>,
    min_workspaces: u32,
    right_indicators: Option<&'a RightIndicatorsHook>,
    zone_indicators: Option<&'a ZoneIndicatorsHook>,
    bar_anchors: Option<&'a Arc<BarAnchorRegistry>>,
    local_rects: Option<&'a Arc<Mutex<HashMap<String, LogicalRect>>>>,
}

#[derive(Clone, Debug)]
struct BarAnchorTransform {
    edge: BarEdge,
    bar_thickness: f32,
    floating_margins: Option<(f32, f32)>,
    output_size: (f32, f32),
    bleed_px: f32,
    monitor_name: Option<String>,
    monitor_global_id: Option<u32>,
}

fn sanitize_bar_local_rect(rect: [f32; 4]) -> Option<LogicalRect> {
    if !rect.iter().all(|v| v.is_finite()) || rect[2] <= 0.0 || rect[3] <= 0.0 {
        return None;
    }
    Some(LogicalRect::from_array(rect))
}

impl BarAnchorTransform {
    fn from_context(
        ctx: &SurfaceContext,
        look: &KylverLook,
        edge: BarEdge,
        background: BarBackgroundMode,
        metrics: BarMetrics,
        notch: Option<&NotchSpec>,
    ) -> Self {
        let bar_cfg = &ctx.snapshot.config.bar;
        let base_thickness = metrics.bar_thickness(edge);
        let bar_thickness = if bar_cfg.display_cutouts_enabled {
            notch.map_or(base_thickness, |n| {
                n.effective_bar_size(edge, base_thickness)
            })
        } else {
            base_thickness
        };
        let floating_margins = bar_cfg
            .floating
            .then_some((bar_cfg.floating_margin_x, bar_cfg.floating_margin_y));
        let bleed_px = look.bar_shadow_bleed_px(
            bar_cfg.floating,
            background == BarBackgroundMode::Transparent,
        );
        Self {
            edge,
            bar_thickness,
            floating_margins,
            output_size: ctx.output_size(),
            bleed_px,
            monitor_name: ctx.output_name().map(str::to_owned),
            monitor_global_id: ctx.output.as_ref().map(|o| o.global_name),
        }
    }

    fn translate_local_logical_rect(&self, local: LogicalRect) -> LogicalRect {
        translate_bar_rect_to_monitor_with_bleed(
            local,
            self.edge,
            self.bar_thickness,
            self.floating_margins,
            self.output_size,
            self.bleed_px,
        )
    }

    fn translate_local_rect(&self, rect: [f32; 4]) -> Option<LogicalRect> {
        sanitize_bar_local_rect(rect).map(|local| self.translate_local_logical_rect(local))
    }
}

struct BarAnchorContext<'a> {
    transform: BarAnchorTransform,
    bar_anchors: Option<&'a Arc<BarAnchorRegistry>>,
    local_rects: Option<&'a Arc<Mutex<HashMap<String, LogicalRect>>>>,
}

fn builtin_bar_anchor_meta(key: &str) -> (BarSection, usize, bool) {
    if key == "bar-launcher-btn" {
        return (BarSection::Left, 0, true);
    }
    if let Some(ws_str) = key.strip_prefix("bar-ws-")
        && let Ok(ws_num) = ws_str.parse::<usize>()
    {
        return (BarSection::Left, ws_num, false);
    }
    match key {
        "bar-active-window" => (BarSection::CenterBegin, 0, false),
        "bar-clock" => (BarSection::Center, 0, false),
        "bar-floating-indicator" => (BarSection::Right, 0, false),
        _ => (BarSection::Right, 100, false),
    }
}

fn record_builtin_bar_anchor(
    registry: &BarAnchorRegistry,
    key: &str,
    translated: LogicalRect,
    monitor_name: Option<&str>,
    monitor_global_id: Option<u32>,
) {
    let (section, order, has_panel) = builtin_bar_anchor_meta(key);
    registry.record(BarWidgetAnchor {
        owner_id: key.to_owned(),
        monitor_name: monitor_name.unwrap_or("primary").to_owned(),
        monitor_global_id,
        section,
        order,
        rect: translated,
        has_panel,
    });
}

fn attach_bar_control_anchor_and_tooltip<S: StatusBarActionSink>(
    mut node: El,
    key: &str,
    tooltip_text: Option<String>,
    anchor_ctx: &BarAnchorContext<'_>,
) -> El {
    let initial_local = anchor_ctx.local_rects.and_then(|cache| {
        cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(key)
            .copied()
    });
    let local_cell: Arc<Mutex<Option<LogicalRect>>> = Arc::new(Mutex::new(initial_local));

    let key_for_layout = key.to_owned();
    let cell_for_layout = Arc::clone(&local_cell);
    let transform_for_layout = anchor_ctx.transform.clone();
    let anchors_for_layout = anchor_ctx.bar_anchors.cloned();
    let local_rects_for_layout = anchor_ctx.local_rects.cloned();
    node = node.on_layout(move |sink: &mut S, rect: [f32; 4]| {
        sink.record_layout(&key_for_layout, rect);
        if let Some(local) = sanitize_bar_local_rect(rect) {
            *cell_for_layout
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(local);
            if let Some(cache) = &local_rects_for_layout {
                cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(key_for_layout.clone(), local);
            }
            if !sink.handles_bar_anchor_registry()
                && let Some(reg) = &anchors_for_layout
            {
                let translated = transform_for_layout.translate_local_logical_rect(local);
                record_builtin_bar_anchor(
                    reg,
                    &key_for_layout,
                    translated,
                    transform_for_layout.monitor_name.as_deref(),
                    transform_for_layout.monitor_global_id,
                );
            }
        }
    });

    if let Some(text) = tooltip_text {
        let key_for_hover = key.to_owned();
        let cell_for_hover = Arc::clone(&local_cell);
        let transform_for_hover = anchor_ctx.transform.clone();
        let local_rects_for_hover = anchor_ctx.local_rects.cloned();
        let anchors_for_hover = anchor_ctx.bar_anchors.cloned();
        node = node.on_hover_change(move |sink: &mut S, hovered: bool, _tx: &mut Tx| {
            if hovered {
                let anchor_rect = sink
                    .translated_layout_rect(&key_for_hover)
                    .or_else(|| {
                        let local = (*cell_for_hover
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner))
                        .or_else(|| {
                            local_rects_for_hover.as_ref().and_then(|cache| {
                                cache
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .get(&key_for_hover)
                                    .copied()
                            })
                        });
                        local.map(|r| transform_for_hover.translate_local_logical_rect(r))
                    })
                    .or_else(|| {
                        anchors_for_hover
                            .as_ref()
                            .and_then(|reg| {
                                reg.get(
                                    transform_for_hover.monitor_name.as_deref(),
                                    transform_for_hover.monitor_global_id,
                                    &key_for_hover,
                                )
                            })
                            .map(|entry| entry.rect)
                    });
                sink.emit_action(ShellAction::ShowTooltip {
                    owner: key_for_hover.clone(),
                    text: text.clone(),
                    anchor_rect,
                    monitor_name: transform_for_hover.monitor_name.clone(),
                    monitor_global_id: transform_for_hover.monitor_global_id,
                    is_panel: false,
                });
            } else {
                sink.emit_action(ShellAction::HideTooltip {
                    owner: Some(key_for_hover.clone()),
                });
            }
        });
    }

    node
}

fn render_status_bar<S: StatusBarActionSink>(
    ctx: &SurfaceContext,
    look: &KylverLook,
    params: &RenderBarParams<'_>,
) -> El {
    let floating = ctx.snapshot.config.bar.floating;
    let bar_cfg = &ctx.snapshot.config.bar;
    let anchor_ctx = BarAnchorContext {
        transform: BarAnchorTransform::from_context(
            ctx,
            look,
            params.edge,
            params.background,
            params.metrics,
            params.notch,
        ),
        bar_anchors: params.bar_anchors,
        local_rects: params.local_rects,
    };
    let bar_width = if ctx.logical_size.0.is_finite() && ctx.logical_size.0 > 0.0 {
        ctx.logical_size.0
    } else {
        ctx.output_size().0
    };
    let compact_horizontal = params.edge.is_horizontal()
        && bar_width > 0.0
        && bar_width < 1180.0 * params.metrics.font_scale;
    let workspace_slots = build_workspace_slots(&ctx.snapshot.compositor, params.min_workspaces);
    let focused_floating = ctx
        .snapshot
        .compositor
        .focused_window()
        .is_some_and(|w| w.floating);
    let hide_window_title_for_space = compact_horizontal
        && bar_width < 1120.0 * params.metrics.font_scale
        && params.right_indicators.is_some()
        && (workspace_slots.len() > 5 || ctx.snapshot.capture.status.recording || focused_floating);

    let (left_ext, center_begin_ext, center_ext, center_end_ext, right_ext) =
        if let Some(zone_hook) = params.zone_indicators {
            (
                zone_hook(ctx, look, params.edge, params.metrics, BarSection::Left),
                zone_hook(
                    ctx,
                    look,
                    params.edge,
                    params.metrics,
                    BarSection::CenterBegin,
                ),
                zone_hook(ctx, look, params.edge, params.metrics, BarSection::Center),
                zone_hook(
                    ctx,
                    look,
                    params.edge,
                    params.metrics,
                    BarSection::CenterEnd,
                ),
                Some(zone_hook(
                    ctx,
                    look,
                    params.edge,
                    params.metrics,
                    BarSection::Right,
                )),
            )
        } else {
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), None)
        };

    let luau_provides_workspaces = match bar_cfg.layout.as_ref() {
        Some(layout) => layout.contains("kylver.workspaces").is_some(),
        None => !left_ext.is_empty(),
    };
    let luau_provides_clock = match bar_cfg.layout.as_ref() {
        Some(layout) => layout.contains("kylver.clock").is_some(),
        None => !center_ext.is_empty(),
    };

    let mut left = vec![brand_launcher_button::<S>(
        ctx,
        look,
        params.edge,
        params.metrics,
        &anchor_ctx,
    )];
    if !luau_provides_workspaces {
        left.push(workspace_strip::<S>(
            ctx,
            look,
            params.edge,
            params.min_workspaces,
            params.metrics,
            &anchor_ctx,
        ));
    }
    left.extend(left_ext);

    let mut center_begin = Vec::new();
    if params.edge.is_horizontal()
        && bar_cfg.show_window_title
        && !hide_window_title_for_space
        && let Some(chip) =
            active_window_chip::<S>(ctx, look, params.metrics, compact_horizontal, &anchor_ctx)
    {
        center_begin.push(chip);
    }
    center_begin.extend(center_begin_ext);

    let mut center = Vec::new();
    if bar_cfg.show_clock && !luau_provides_clock {
        center.push(clock_chip::<S>(
            ctx,
            look,
            params.edge,
            params.metrics,
            &anchor_ctx,
        ));
    }
    center.extend(center_ext);

    let center_end = center_end_ext;

    let mut right = Vec::new();
    if let Some(float_badge) =
        floating_indicator_badge::<S>(ctx, look, params.edge, params.metrics, &anchor_ctx)
    {
        right.push(float_badge);
    }
    if let Some(zone_right) = right_ext {
        right.extend(zone_right);
    } else if let Some(hook) = params.right_indicators {
        right.extend(hook(ctx, look, params.edge, params.metrics));
    } else {
        right.push(fallback_capture_controls::<S>(
            ctx,
            look,
            params.edge,
            params.metrics,
        ));
    }

    let zones = FiveZoneSlots {
        left,
        center_begin,
        center,
        center_end,
        right,
    };

    let bar_fx = look.effects.for_bar();
    let shadow_bleed = look.bar_shadow_bleed_px(
        floating,
        params.background == BarBackgroundMode::Transparent,
    );
    let output_size = ctx.output_size();
    let bleed_insets = compute_bar_bleed_insets(
        params.edge,
        (
            output_size.0.max(DEFAULT_OUTPUT_WIDTH.min(output_size.0)),
            output_size.1.max(DEFAULT_OUTPUT_HEIGHT.min(output_size.1)),
        ),
        floating.then_some((bar_cfg.floating_margin_x, bar_cfg.floating_margin_y)),
        shadow_bleed,
    );

    let options = FiveZoneBarOptions {
        key: "status-bar-root",
        edge: params.edge,
        metrics: params.metrics,
        background: params.background,
        floating,
        center_beside_right: false,
        notch_floor: None,
        item_gap: 4.0 * params.metrics.font_scale,
        effects: Some(bar_fx),
        shadow_bleed: bleed_insets.inward,
        shadow_bleed_outer: bleed_insets.outer,
        shadow_bleed_side: bleed_insets.side,
        show_border: bar_fx.bar_border,
    }
    .with_notch(params.notch);

    compose_five_zone_bar(options, zones, look)
}

fn brand_launcher_button<S: StatusBarActionSink>(
    ctx: &SurfaceContext,
    look: &KylverLook,
    edge: BarEdge,
    metrics: BarMetrics,
    anchor_ctx: &BarAnchorContext<'_>,
) -> El {
    let launcher_open =
        ctx.is_popout_owner(DEFAULT_LAUNCHER_PANEL_ID) || ctx.is_popout_owner("launcher");

    let btn = crate::bar::chrome::bar_icon_button_el(
        BarIconButtonSpec {
            key: "bar-launcher-btn",
            a11y_label: "Toggle Kylver Start Menu",
            glyph: BarGlyph::Lucide(IconName::KylverLogo),
            slot: BarSlotKind::Icon,
            bar_edge: edge,
            active: launcher_open,
            icon_color: Some(look.text_accent),
            accent_color: Some(look.accent),
            metrics,
        },
        look,
    )
    .on_press(|sink: &mut S| {
        sink.emit_action(ShellAction::ToggleLauncher(None));
    });

    attach_bar_control_anchor_and_tooltip::<S>(
        btn,
        "bar-launcher-btn",
        Some("Start Menu (Mod+Space)".to_owned()),
        anchor_ctx,
    )
}

fn workspace_strip<S: StatusBarActionSink>(
    ctx: &SurfaceContext,
    look: &KylverLook,
    edge: BarEdge,
    min_workspaces: u32,
    metrics: BarMetrics,
    anchor_ctx: &BarAnchorContext<'_>,
) -> El {
    let kit = &look.kit;
    let compositor = &ctx.snapshot.compositor;
    let slots = build_workspace_slots(compositor, min_workspaces);
    let horizontal = edge.is_horizontal();
    let thickness = metrics.bar_thickness(edge);
    let slot_main = 24.0 * metrics.font_scale;
    let font_ws = TextStyle::new(11.5 * metrics.font_scale, 600.0);

    let mut strip = if horizontal {
        row()
            .key("bar-workspaces")
            .role("tablist")
            .label("Workspaces")
            .h(thickness)
            .gap(2.0)
            .items_center()
    } else {
        col()
            .key("bar-workspaces")
            .role("tablist")
            .label("Workspaces")
            .w(thickness)
            .gap(2.0)
            .items_center()
    };

    for item in slots {
        let ws_id = item.id;
        let active = item.active;
        let occupied = item.window_count > 0;
        let key_str = format!("bar-ws-{ws_id}");

        let fill = if active {
            kit.alpha(look.accent, 0.20)
        } else if item.urgent {
            kit.alpha(look.text_warning, 0.16)
        } else {
            kit.alpha(look.bg_bar, 0.0)
        };
        let ink = if active {
            look.text_accent
        } else if item.urgent {
            look.text_warning
        } else if occupied {
            look.text_strong
        } else {
            kit.alpha(look.text_muted, 0.72)
        };

        let content = if active && let Some(layout_icon) = resolve_layout_icon(&item.layout_id) {
            icon_el(layout_icon, metrics.icon_size, ink)
        } else {
            text(ws_id.to_string()).font(font_ws).color(ink)
        };

        let tooltip_text = if active {
            format!(
                "Workspace {ws_id} ({}) — Click to cycle layout",
                format_layout_label(&item.layout_id)
            )
        } else if item.window_count == 1 {
            format!("Workspace {ws_id} (1 window)")
        } else {
            format!("Workspace {ws_id} ({} windows)", item.window_count)
        };
        let label = if active {
            format!(
                "Workspace {ws_id} ({}) — click to cycle layout",
                format_layout_label(&item.layout_id)
            )
        } else {
            format!("Workspace {ws_id}")
        };

        let mut pill = el()
            .key(key_str.clone())
            .role("tab")
            .label(label)
            .center()
            .radius(metrics.corner_radius)
            .fill(fill)
            .hover_fill(kit.alpha(look.text_strong, 0.08))
            .press_fill(kit.alpha(look.text_strong, 0.18))
            .press_scale(0.9)
            .cursor(Cursor::Pointer)
            .on_press(move |sink: &mut S| {
                if active {
                    sink.emit_action(ShellAction::CycleLayout);
                } else {
                    sink.emit_action(ShellAction::SwitchWorkspace(ws_id));
                }
            })
            .child(content);

        pill = if horizontal {
            pill.w(slot_main).h(thickness)
        } else {
            pill.w(thickness).h(slot_main)
        };

        if active {
            pill = pill.border_sides(
                active_indicator_sides(edge, metrics.active_indicator_thickness),
                look.accent,
            );
        } else if occupied {
            pill = pill.border_sides(
                active_indicator_sides(edge, 1.5),
                kit.alpha(look.text_muted, 0.55),
            );
        }

        pill = attach_bar_control_anchor_and_tooltip::<S>(
            pill,
            &key_str,
            Some(tooltip_text),
            anchor_ctx,
        );

        strip = strip.child(pill);
    }

    strip
}

fn active_window_chip<S: StatusBarActionSink>(
    ctx: &SurfaceContext,
    look: &KylverLook,
    metrics: BarMetrics,
    compact: bool,
    anchor_ctx: &BarAnchorContext<'_>,
) -> Option<El> {
    let title = focused_window_title(&ctx.snapshot.compositor)?;
    let font_title = TextStyle::new(11.0 * metrics.font_scale, 400.0);
    let max_width = if compact {
        140.0 * metrics.font_scale
    } else {
        240.0 * metrics.font_scale
    };

    let chip = row()
        .key("bar-active-window")
        .h(metrics.size_horizontal)
        .max_w(max_width)
        .shrink()
        .min_w(0.0)
        .px(6.0 * metrics.font_scale)
        .items_center()
        .child(
            text(title)
                .font(font_title)
                .color(look.text_muted)
                .shrink()
                .min_w(0.0)
                .truncate(),
        );

    Some(attach_bar_control_anchor_and_tooltip::<S>(
        chip,
        "bar-active-window",
        None,
        anchor_ctx,
    ))
}

fn clock_chip<S: StatusBarActionSink>(
    ctx: &SurfaceContext,
    look: &KylverLook,
    edge: BarEdge,
    metrics: BarMetrics,
    anchor_ctx: &BarAnchorContext<'_>,
) -> El {
    let kit = &look.kit;
    let clock = &ctx.snapshot.clock;
    let active = ctx.is_popout_owner("clock");
    let font_date = TextStyle::new(11.0 * metrics.font_scale, 400.0);
    // Use monospace digits so per-second clock updates never jitter horizontally and trigger
    // Rune layout spring animations across the 5-zone bar.
    let font_time = TextStyle::new(11.5 * metrics.font_scale, 600.0).family(Family::Mono);

    let mut chip = if edge.is_horizontal() {
        row()
            .key("bar-clock")
            .role("status")
            .label(format!("{} {}", clock.date_short, clock.time_seconds))
            .h(metrics.size_horizontal)
            .px(8.0 * metrics.font_scale)
            .gap(6.0 * metrics.font_scale)
            .items_center()
            .radius(metrics.corner_radius)
            .hover_fill(kit.alpha(look.text_strong, 0.08))
            .press_fill(kit.alpha(look.text_strong, 0.18))
            .instant_changes()
            .child(
                text(&clock.date_short)
                    .font(font_date)
                    .color(look.text_muted),
            )
            .child(
                text(&clock.time_seconds)
                    .font(font_time)
                    .color(look.text_strong),
            )
    } else {
        let mut parts = clock.time_short.split(':');
        let hh = parts.next().unwrap_or(&clock.time_short);
        let mm = parts.next().unwrap_or("");
        col()
            .key("bar-clock")
            .role("status")
            .label(format!("{} {}", clock.date_short, clock.time_short))
            .w(metrics.size_vertical)
            .py(4.0 * metrics.font_scale)
            .gap(1.0)
            .items_center()
            .radius(metrics.corner_radius)
            .hover_fill(kit.alpha(look.text_strong, 0.08))
            .child(text(hh).font(font_time).color(look.text_strong))
            .child(text(mm).font(font_date).color(look.text_muted))
    };

    if active {
        chip = chip.border_sides(
            active_indicator_sides(edge, metrics.active_indicator_thickness),
            look.accent,
        );
    }

    attach_bar_control_anchor_and_tooltip::<S>(chip, "bar-clock", None, anchor_ctx)
}

fn floating_indicator_badge<S: StatusBarActionSink>(
    ctx: &SurfaceContext,
    look: &KylverLook,
    edge: BarEdge,
    metrics: BarMetrics,
    anchor_ctx: &BarAnchorContext<'_>,
) -> Option<El> {
    let focused = ctx.snapshot.compositor.focused_window()?;
    if !focused.floating {
        return None;
    }
    let win_id = focused.id;
    let kit = &look.kit;
    let font_badge = TextStyle::new(10.5 * metrics.font_scale, 600.0);

    let badge = if edge.is_horizontal() {
        row()
            .key("bar-floating-indicator")
            .role("button")
            .label("Focused window is floating — click to tile")
            .h((metrics.size_horizontal - 6.0).max(18.0))
            .px(6.0 * metrics.font_scale)
            .gap(4.0 * metrics.font_scale)
            .items_center()
            .radius(metrics.corner_radius)
            .fill(kit.alpha(look.text_warning, 0.18))
            .hover_fill(kit.alpha(look.text_warning, 0.28))
            .press_fill(kit.alpha(look.text_warning, 0.36))
            .cursor(Cursor::Pointer)
            .child(icon_el(
                IconName::LayoutFloating,
                12.0 * metrics.font_scale,
                look.text_warning,
            ))
            .child(text("FLT").font(font_badge).color(look.text_warning))
    } else {
        el().key("bar-floating-indicator")
            .role("button")
            .label("Focused window is floating — click to tile")
            .w(metrics.size_vertical)
            .h(metrics.status_slot)
            .center()
            .radius(metrics.corner_radius)
            .fill(kit.alpha(look.text_warning, 0.18))
            .cursor(Cursor::Pointer)
            .child(icon_el(
                IconName::LayoutFloating,
                12.5 * metrics.font_scale,
                look.text_warning,
            ))
    }
    .on_press(move |sink: &mut S| {
        sink.emit_action(ShellAction::ToggleFloat(win_id));
    });

    Some(attach_bar_control_anchor_and_tooltip::<S>(
        badge,
        "bar-floating-indicator",
        Some("Focused window is floating — Click to tile".to_owned()),
        anchor_ctx,
    ))
}

fn fallback_capture_controls<S: StatusBarActionSink>(
    ctx: &SurfaceContext,
    look: &KylverLook,
    edge: BarEdge,
    metrics: BarMetrics,
) -> El {
    let kit = &look.kit;
    let status = &ctx.snapshot.capture.status;
    let btn_h = (metrics.size_horizontal - 4.0).max(20.0);
    let icon_sz = 13.0 * metrics.font_scale;

    let shot_btn = el()
        .key("bar-capture-screenshot")
        .role("button")
        .label("Open screenshot capture overlay")
        .size(btn_h, btn_h)
        .items_center()
        .justify_center()
        .radius(metrics.corner_radius)
        .hover_fill(kit.alpha(look.text_strong, 0.10))
        .press_fill(kit.alpha(look.text_strong, 0.20))
        .cursor(Cursor::Pointer)
        .instant_changes()
        .on_press(|sink: &mut S| {
            sink.emit_action(ShellAction::OpenCaptureOverlay(Some(
                "screenshot".to_owned(),
            )));
        })
        .child(icon_el(IconName::Camera, icon_sz, look.text_base));

    let rec_el = if status.recording {
        let secs = status.elapsed_ms / 1000;
        let label = format!("REC {:02}:{:02}", secs / 60, secs % 60);
        row()
            .key("bar-capture-recording")
            .role("button")
            .label("Stop screen recording")
            .h(btn_h)
            .px(7.0 * metrics.font_scale)
            .gap(4.0 * metrics.font_scale)
            .items_center()
            .radius(999.0)
            .fill(kit.alpha(look.border_danger, 0.20))
            .border(1.0, look.border_danger)
            .hover_fill(kit.alpha(look.border_danger, 0.30))
            .cursor(Cursor::Pointer)
            .instant_changes()
            .on_press(|sink: &mut S| {
                if let Ok(args_json) =
                    serde_json::to_string(&kylver_protocol::ipc::CaptureAction::RecordStop)
                {
                    sink.emit_action(ShellAction::CaptureRequest {
                        action: "record-stop".to_owned(),
                        args_json,
                    });
                }
            })
            .child(icon_el(
                IconName::Square,
                10.0 * metrics.font_scale,
                look.border_danger,
            ))
            .child(
                text(label)
                    .font(TextStyle::new(11.0 * metrics.font_scale, 600.0).family(Family::Mono))
                    .color(look.border_danger),
            )
    } else {
        el().key("bar-capture-record")
            .role("button")
            .label("Open video recording capture overlay")
            .size(btn_h, btn_h)
            .items_center()
            .justify_center()
            .radius(metrics.corner_radius)
            .hover_fill(kit.alpha(look.text_strong, 0.10))
            .press_fill(kit.alpha(look.text_strong, 0.20))
            .cursor(Cursor::Pointer)
            .instant_changes()
            .on_press(|sink: &mut S| {
                sink.emit_action(ShellAction::OpenCaptureOverlay(Some("video".to_owned())));
            })
            .child(icon_el(IconName::Video, icon_sz, look.text_base))
    };

    if edge.is_horizontal() {
        row()
            .key("bar-capture-controls")
            .gap(2.0)
            .items_center()
            .instant_changes()
            .child(shot_btn)
            .child(rec_el)
    } else {
        col()
            .key("bar-capture-controls")
            .gap(2.0)
            .items_center()
            .instant_changes()
            .child(shot_btn)
            .child(rec_el)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use kylver_protocol::ipc::{
        CompositorSnapshot, OutputSummary, WindowSummary, WorkspaceSnapshot,
    };
    use kylver_protocol::shm_ring::ShmRingReader;
    use kylver_services::ServiceHub;
    use rune::{FontSmoothing, PointerButton};

    use super::*;

    fn demo_snapshot(
        active_ws: u32,
        floating: bool,
        background: BarBackgroundMode,
    ) -> Arc<ShellSnapshot> {
        let hub = ServiceHub::offline();
        hub.update_compositor_snapshot(CompositorSnapshot {
            wayland_display: "wayland-test".to_owned(),
            xwayland_display: None,
            active_workspace: active_ws,
            active_layout: "dwindle".to_owned(),
            available_layouts: vec![
                "master".to_owned(),
                "dwindle".to_owned(),
                "scroll".to_owned(),
                "floating".to_owned(),
            ],
            focused_window_id: Some(77),
            shell_connected: true,
            theme_name: "kylver-dark".to_owned(),
            roundness_percent: 100,
            workspaces: vec![
                WorkspaceSnapshot {
                    id: 1,
                    name: "1".to_owned(),
                    layout_id: "dwindle".to_owned(),
                    window_count: 2,
                    active: active_ws == 1,
                    urgent: false,
                },
                WorkspaceSnapshot {
                    id: 3,
                    name: "3".to_owned(),
                    layout_id: "scroll".to_owned(),
                    window_count: 1,
                    active: active_ws == 3,
                    urgent: false,
                },
                WorkspaceSnapshot {
                    id: 7,
                    name: "7".to_owned(),
                    layout_id: "master".to_owned(),
                    window_count: 1,
                    active: active_ws == 7,
                    urgent: false,
                },
            ],
            windows: vec![
                WindowSummary {
                    id: 77,
                    app_id: "foot".to_owned(),
                    title: "cargo test --workspace — ~/dev/kylver-de".to_owned(),
                    workspace_id: active_ws,
                    focused: true,
                    floating,
                    fullscreen: false,
                    maximized: false,
                    urgent: false,
                    geometry: [12, 42, 700, 846],
                    ..WindowSummary::default()
                },
                WindowSummary {
                    id: 78,
                    app_id: "firefox".to_owned(),
                    title: "Documentation".to_owned(),
                    workspace_id: 1,
                    focused: false,
                    floating: false,
                    fullscreen: false,
                    maximized: false,
                    urgent: false,
                    geometry: [724, 42, 704, 846],
                    ..WindowSummary::default()
                },
            ],
            outputs: vec![OutputSummary {
                name: "DP-1".to_owned(),
                width: 1440,
                height: 900,
                refresh_mhz: 60_000,
                scale_120: 120,
                focused: true,
                ..OutputSummary::default()
            }],
            panels: Vec::new(),
            capture: Default::default(),
            overview: None,
            compositor_fps: 60,
            compositor_cpu_tenths: 10,
            ..CompositorSnapshot::default()
        });
        let mut snap = hub.snapshot();
        snap.config.bar.background = background;
        Arc::new(snap)
    }

    fn make_test_bar(
        active_ws: u32,
        floating: bool,
        background: BarBackgroundMode,
    ) -> RunePanelComponent<StatusBarState> {
        let output = OutputInfo::new(1, "DP-1", 1440.0, 900.0, 1.0, 60_000);
        let snap = demo_snapshot(active_ws, floating, background);
        let ctx = SurfaceContext::new(
            bar_panel_id(&output.connector_name),
            snap,
            Some(output.clone()),
            (1440.0, 30.0),
            1.0,
            true,
        );
        StatusBar::for_output(&output)
            .with_shell_fonts(embedded_shell_fonts())
            .into_rune_component(ctx)
            .expect("create status bar rune component")
    }

    fn click_rect_center(
        component: &mut RunePanelComponent<StatusBarState>,
        key: &str,
        dispatcher: &ShellDispatcher,
    ) {
        let rect = component
            .cpu_runtime()
            .runtime()
            .state
            .layout_rect(key)
            .unwrap_or_else(|| panic!("expected layout rect for `{key}`"));
        let cx = rect.x + rect.width * 0.5;
        let cy = rect.y + rect.height * 0.5;
        component.on_pointer_move(cx, cy);
        component.on_pointer_button(cx, cy, PointerButton::Primary, true);
        component.on_pointer_button(cx, cy, PointerButton::Primary, false);
        let _ = component
            .step_frame(1.0 / 60.0, dispatcher)
            .expect("step after click");
    }

    fn next_non_tooltip_action(rx: &mpsc::Receiver<ShellAction>) -> ShellAction {
        while let Ok(action) = rx.try_recv() {
            if !matches!(
                action,
                ShellAction::ShowTooltip { .. } | ShellAction::HideTooltip { .. }
            ) {
                return action;
            }
        }
        panic!("expected a non-tooltip ShellAction")
    }

    #[test]
    fn workspace_slots_include_minimum_five_plus_higher_occupied_workspace() {
        let snap = demo_snapshot(1, false, BarBackgroundMode::Opaque);
        let slots = build_workspace_slots(&snap.compositor, DEFAULT_MIN_WORKSPACES);
        let ids: Vec<u32> = slots.iter().map(|s| s.id).collect();
        assert_eq!(ids, vec![1, 2, 3, 4, 5, 7]);
        assert!(slots[0].active);
        assert_eq!(slots[0].layout_id, "dwindle");
        assert_eq!(slots[0].window_count, 2);
        assert!(!slots[2].active);
        assert_eq!(slots[2].window_count, 1);
        assert_eq!(slots[5].id, 7);
        assert_eq!(slots[5].window_count, 1);
    }

    #[test]
    fn clicking_workspace_pills_and_brand_button_dispatches_expected_actions() {
        let mut bar = make_test_bar(1, true, BarBackgroundMode::Opaque);
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);

        // Two initial steps lay out elements and deliver `on_layout` rects into StatusBarState.
        let _ = bar.step_frame(0.0, &dispatcher).expect("frame 1");
        bar.cpu_runtime_mut().mark_dirty();
        let _ = bar.step_frame(1.0 / 60.0, &dispatcher).expect("frame 2");

        // 1. Clicking inactive workspace pill 3 queues ShellAction::SwitchWorkspace(3).
        click_rect_center(&mut bar, "bar-ws-3", &dispatcher);
        assert_eq!(
            next_non_tooltip_action(&rx),
            ShellAction::SwitchWorkspace(3)
        );

        // 2. Clicking already-active workspace pill 1 queues ShellAction::CycleLayout.
        click_rect_center(&mut bar, "bar-ws-1", &dispatcher);
        assert_eq!(next_non_tooltip_action(&rx), ShellAction::CycleLayout);

        // 3. Clicking Kylver brand/launcher badge queues ShellAction::ToggleLauncher(None).
        click_rect_center(&mut bar, "bar-launcher-btn", &dispatcher);
        assert_eq!(
            next_non_tooltip_action(&rx),
            ShellAction::ToggleLauncher(None)
        );

        // 4. Right-hand layout chip and window count pill are no longer rendered.
        assert!(
            bar.cpu_runtime()
                .runtime()
                .state
                .layout_rect("bar-layout-chip")
                .is_none(),
            "bar-layout-chip must not be rendered"
        );
        assert!(
            bar.cpu_runtime()
                .runtime()
                .state
                .layout_rect("bar-window-count")
                .is_none(),
            "bar-window-count must not be rendered"
        );

        // 5. Clicking floating indicator badge queues ShellAction::ToggleFloat(77).
        click_rect_center(&mut bar, "bar-floating-indicator", &dispatcher);
        assert_eq!(next_non_tooltip_action(&rx), ShellAction::ToggleFloat(77));
    }

    #[test]
    fn cpu_panel_runtime_steps_full_status_bar_into_shm_ring_without_gpu() {
        let mut bar = make_test_bar(1, false, BarBackgroundMode::Glassy);
        let dispatcher = ShellDispatcher::noop();

        assert_eq!(bar.spec().panel_id, "bar:DP-1");
        assert_eq!(bar.spec().role, PanelRole::Bar);
        assert_eq!(bar.spec().layer, SurfaceLayer::Bar);
        assert_eq!(bar.spec().keyboard_mode, KeyboardMode::None);
        assert_eq!(bar.spec().exclusive_zone, Some((BarEdge::Top, 30)));
        assert_eq!(bar.interested_slices(), &STATUS_BAR_SLICES);
        assert_eq!(bar.cpu_runtime().font_smoothing(), FontSmoothing::Off);

        let meta = bar
            .step_frame(0.0, &dispatcher)
            .expect("step status bar frame")
            .expect("initial status bar frame must commit");
        assert!(meta.instance_count > 0, "expected non-empty Rune instances");
        assert!(
            meta.atlas_dirty_y_end > meta.atlas_dirty_y_start,
            "expected non-empty R8 glyph atlas rows"
        );
        assert!(
            meta.glass.blur_px > 0,
            "Glassy bar must emit non-zero PanelGlassSpec blur_px"
        );
        assert!(meta.glass.opacity_u8 > 0 && meta.glass.opacity_u8 < u8::MAX);

        // Verify ShmRingReader reads back valid instances and non-zero R8 glyph atlas coverage.
        let fd = bar
            .cpu_runtime()
            .try_clone_ring_fd()
            .expect("clone ring fd");
        let reader =
            ShmRingReader::from_fd(fd, bar.ring_byte_size() as usize).expect("open ring reader");
        reader
            .layout()
            .validate_commit(&meta)
            .expect("valid commit metadata");

        let mut instances = Vec::new();
        reader
            .read_slot_instances(meta.slot_idx as usize, meta.instance_count, &mut instances)
            .expect("read instances");
        assert!(!instances.is_empty());

        let mut atlas_rows = Vec::new();
        reader
            .read_slot_atlas_rows(
                meta.slot_idx as usize,
                meta.atlas_dirty_y_start,
                meta.atlas_dirty_y_end,
                &mut atlas_rows,
            )
            .expect("read R8 atlas rows");
        assert!(
            atlas_rows.iter().any(|&px| px > 0),
            "expected non-zero R8 glyph coverage in ShmRing"
        );

        // Settle any pending animation frames and verify idle suppression returns None.
        let mut steps = 0;
        while bar.needs_frame() && steps < 60 {
            let _ = bar.step_frame(1.0 / 60.0, &dispatcher).expect("settle");
            steps += 1;
        }
        assert!(
            bar.step_frame(1.0 / 60.0, &dispatcher)
                .expect("idle step")
                .is_none(),
            "settled status bar must emit None when idle"
        );
    }

    #[test]
    fn bar_commands_show_hide_and_toggle_dispatch_and_update_visibility() {
        let mut bar = make_test_bar(1, false, BarBackgroundMode::Opaque);
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);

        let hide = bar
            .on_command("hide", &[], &dispatcher)
            .expect("hide command succeeds");
        assert_eq!(hide["visible"], false);
        assert_eq!(
            rx.try_recv().expect("hide action"),
            ShellAction::HidePanel("bar:DP-1".to_owned())
        );

        let show = bar
            .on_command("show", &[], &dispatcher)
            .expect("show command succeeds");
        assert_eq!(show["visible"], true);
        assert_eq!(
            rx.try_recv().expect("show action"),
            ShellAction::ShowPanel("bar:DP-1".to_owned())
        );

        let toggle = bar
            .on_command("toggle", &[], &dispatcher)
            .expect("toggle command succeeds");
        assert_eq!(toggle["visible"], false);
        assert_eq!(
            rx.try_recv().expect("toggle action"),
            ShellAction::TogglePanel("bar:DP-1".to_owned())
        );

        assert!(bar.on_command("unsupported", &[], &dispatcher).is_err());
    }

    #[test]
    fn shell_component_trait_impl_supports_vertical_and_right_indicator_hook() {
        let output = OutputInfo::new(2, "HDMI-A-1", 1920.0, 1080.0, 1.0, 60_000);
        let hook: RightIndicatorsHook = Arc::new(|_ctx, look, _edge, _metrics| {
            vec![
                el().key("slice2-indicator")
                    .w(16.0)
                    .h(16.0)
                    .fill(look.accent),
            ]
        });
        let bar = StatusBar::for_output(&output)
            .with_edge(BarEdge::Left)
            .with_background(BarBackgroundMode::Glassy)
            .with_right_indicators(hook);

        let spec = bar.spec();
        assert_eq!(spec.panel_id, "bar:HDMI-A-1");
        assert_eq!(spec.role, PanelRole::Bar);
        assert_eq!(spec.layer, SurfaceLayer::Bar);
        assert_eq!(spec.keyboard_mode, KeyboardMode::None);
        assert_eq!(spec.exclusive_zone, Some((BarEdge::Left, 32)));
        assert!(spec.glass_blur_px > 0);
        assert_eq!(bar.interested_slices(), &STATUS_BAR_SLICES);

        let snap = demo_snapshot(3, false, BarBackgroundMode::Glassy);
        let ctx = SurfaceContext::new(
            spec.panel_id.clone(),
            snap,
            Some(output),
            (32.0, 1080.0),
            1.0,
            true,
        );
        let dispatcher = ShellDispatcher::noop();
        let mut driver =
            kylver_shell_core::ComponentPanelDriver::new(Box::new(bar), ctx, dispatcher.clone())
                .expect("mount StatusBar as ComponentPanelDriver");

        let meta = driver
            .step_frame(0.0, &dispatcher)
            .expect("step vertical bar")
            .expect("initial vertical frame");
        assert!(meta.instance_count > 0);
        assert!(meta.atlas_dirty_y_end > meta.atlas_dirty_y_start);
    }

    #[test]
    fn notched_status_bar_raises_exclusive_zone_and_shifts_clock_clear_of_cutout() {
        let output = OutputInfo::new(1, "eDP-1", 1440.0, 900.0, 1.0, 60_000);
        let notch = NotchSpec {
            connector: "eDP-1".to_owned(),
            height: 37.0,
            width: 200.0,
            edge: BarEdge::Top,
            notch_floor: None,
        };
        let snap = demo_snapshot(1, false, BarBackgroundMode::Opaque);
        let ctx = SurfaceContext::new(
            bar_panel_id(&output.connector_name),
            snap,
            Some(output.clone()),
            (1440.0, 37.0),
            1.0,
            true,
        );
        let mut bar = StatusBar::for_output(&output)
            .with_notch(Some(notch))
            .with_shell_fonts(embedded_shell_fonts())
            .into_rune_component(ctx)
            .expect("create notched bar");

        assert_eq!(bar.spec().exclusive_zone, Some((BarEdge::Top, 37)));
        let dispatcher = ShellDispatcher::noop();
        let _ = bar.step_frame(0.0, &dispatcher).expect("frame 1");
        bar.cpu_runtime_mut().mark_dirty();
        let _ = bar.step_frame(1.0 / 60.0, &dispatcher).expect("frame 2");

        let clock_rect = bar
            .cpu_runtime()
            .runtime()
            .state
            .layout_rect("bar-clock")
            .expect("clock laid out");
        // Centered 200px notch occupies [620.0, 820.0]; shifted clock must clear x >= 820.0.
        assert!(
            clock_rect.x >= 820.0,
            "expected shifted clock {:?} to clear centered notch [620, 820]",
            clock_rect
        );
    }

    #[test]
    fn context_update_switches_glass_spec_theme_scale_and_active_workspace_behavior() {
        let mut bar = make_test_bar(1, false, BarBackgroundMode::Opaque);
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);

        assert_eq!(bar.glass_spec().blur_px, 0);
        assert_eq!(bar.glass_spec().opacity_u8, u8::MAX);

        // Push updated context with active workspace 3, Glassy background, and Tokyo Night theme.
        let output = OutputInfo::new(1, "DP-1", 1440.0, 900.0, 1.0, 60_000);
        let mut next_snap = (*demo_snapshot(3, false, BarBackgroundMode::Glassy)).clone();
        next_snap.theme.tokens = kylver_tokens::tokyo_night();
        next_snap.theme.tokens.typography.base_size = 15.0;
        next_snap.theme.revision += 1;
        let next_ctx = SurfaceContext::new(
            bar_panel_id(&output.connector_name),
            Arc::new(next_snap),
            Some(output),
            (1440.0, 38.0),
            1.0,
            true,
        );

        bar.on_context(&next_ctx);
        assert!(
            bar.glass_spec().blur_px > 0,
            "glass_spec must update dynamically to Glassy"
        );
        assert_eq!(bar.cpu_runtime().runtime().state.look.name, "tokyo-night");
        assert!(
            (bar.cpu_runtime()
                .runtime()
                .state
                .effective_metrics()
                .font_scale
                - 1.25)
                .abs()
                < 1e-5
        );

        let _ = bar.step_frame(0.0, &dispatcher).expect("frame 1");
        bar.cpu_runtime_mut().mark_dirty();
        let _ = bar.step_frame(1.0 / 60.0, &dispatcher).expect("frame 2");

        // Workspace 3 is now active, so clicking it cycles layout; workspace 1 switches to 1.
        click_rect_center(&mut bar, "bar-ws-3", &dispatcher);
        assert_eq!(next_non_tooltip_action(&rx), ShellAction::CycleLayout);
        click_rect_center(&mut bar, "bar-ws-1", &dispatcher);
        assert_eq!(
            next_non_tooltip_action(&rx),
            ShellAction::SwitchWorkspace(1)
        );
    }

    #[test]
    fn status_bar_factory_integrates_with_shell_host_builder() {
        let hub = ServiceHub::offline();
        let cutouts = DisplayCutouts::empty();
        let _host = kylver_shell_core::ShellHost::new(hub.clone())
            .with_bar_factory(status_bar_factory(hub, cutouts));
    }

    #[test]
    fn with_metrics_propagates_to_spec_rune_state_and_shell_component_view() {
        let custom_metrics = BarMetrics::from_base_size(18.0)
            .with_corner_radius(6.0)
            .with_border_width(2.0);
        assert_eq!(custom_metrics.size_horizontal, 45.0);

        let output = OutputInfo::new(1, "DP-1", 1440.0, 900.0, 1.0, 60_000);
        let snap = demo_snapshot(1, false, BarBackgroundMode::Opaque);

        // 1. ShellComponent::spec and ComponentPanelDriver view honor custom metrics.
        let component_bar = StatusBar::for_output(&output).with_metrics(custom_metrics);
        assert_eq!(
            component_bar.spec().exclusive_zone,
            Some((BarEdge::Top, 45))
        );
        let comp_ctx = SurfaceContext::new(
            bar_panel_id(&output.connector_name),
            Arc::clone(&snap),
            Some(output.clone()),
            (1440.0, 45.0),
            1.0,
            true,
        );
        let dispatcher = ShellDispatcher::noop();
        let mut comp_driver = kylver_shell_core::ComponentPanelDriver::new(
            Box::new(component_bar),
            comp_ctx,
            dispatcher.clone(),
        )
        .expect("mount StatusBar with custom metrics");
        let comp_meta = comp_driver
            .step_frame(0.0, &dispatcher)
            .expect("step component driver")
            .expect("initial component commit");
        assert!(comp_meta.instance_count > 0);

        // 2. RunePanelComponent<StatusBarState> honors custom metrics in spec, state, and layout.
        let rune_ctx = SurfaceContext::new(
            bar_panel_id(&output.connector_name),
            snap,
            Some(output.clone()),
            (1440.0, 45.0),
            1.0,
            true,
        );
        let mut rune_bar = StatusBar::for_output(&output)
            .with_metrics(custom_metrics)
            .with_shell_fonts(embedded_shell_fonts())
            .into_rune_component(rune_ctx)
            .expect("create rune bar with custom metrics");

        assert_eq!(rune_bar.spec().exclusive_zone, Some((BarEdge::Top, 45)));
        assert_eq!(
            rune_bar.cpu_runtime().runtime().state.effective_metrics(),
            custom_metrics
        );

        let _ = rune_bar.step_frame(0.0, &dispatcher).expect("frame 1");
        rune_bar.cpu_runtime_mut().mark_dirty();
        let _ = rune_bar
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("frame 2");

        let ws_rect = rune_bar
            .cpu_runtime()
            .runtime()
            .state
            .layout_rect("bar-ws-1")
            .expect("ws-1 laid out");
        assert!(
            (ws_rect.height - 45.0).abs() < 0.5,
            "expected workspace pill height 45.0 from custom metrics, got {}",
            ws_rect.height
        );
        assert!(
            (ws_rect.width - 36.0).abs() < 0.5,
            "expected workspace pill width 24.0 * 1.5 = 36.0, got {}",
            ws_rect.width
        );
    }

    #[test]
    fn workspace_slots_omit_empty_inactive_higher_workspaces_but_keep_occupied_active_or_urgent() {
        let proto = CompositorSnapshot {
            active_workspace: 9,
            active_layout: "master".to_owned(),
            workspaces: vec![
                WorkspaceSnapshot {
                    id: 1,
                    name: "1".to_owned(),
                    layout_id: "master".to_owned(),
                    window_count: 0,
                    active: false,
                    urgent: false,
                },
                WorkspaceSnapshot {
                    id: 6,
                    name: "6".to_owned(),
                    layout_id: "master".to_owned(),
                    window_count: 0,
                    active: false,
                    urgent: false,
                },
                WorkspaceSnapshot {
                    id: 7,
                    name: "7".to_owned(),
                    layout_id: "dwindle".to_owned(),
                    window_count: 2,
                    active: false,
                    urgent: false,
                },
                WorkspaceSnapshot {
                    id: 8,
                    name: "8".to_owned(),
                    layout_id: "scroll".to_owned(),
                    window_count: 0,
                    active: false,
                    urgent: true,
                },
                WorkspaceSnapshot {
                    id: 9,
                    name: "9".to_owned(),
                    layout_id: "floating".to_owned(),
                    window_count: 0,
                    active: true,
                    urgent: false,
                },
            ],
            ..CompositorSnapshot::default()
        };
        let compositor = KylverCompositorSnapshot::from_protocol(proto);
        let slots = build_workspace_slots(&compositor, DEFAULT_MIN_WORKSPACES);
        let ids: Vec<u32> = slots.iter().map(|s| s.id).collect();
        // 1..=5 always shown; 6 is empty+inactive+non-urgent and MUST be omitted;
        // 7 (occupied), 8 (urgent), and 9 (active) MUST remain.
        assert_eq!(ids, vec![1, 2, 3, 4, 5, 7, 8, 9]);
        assert!(!ids.contains(&6));
    }

    #[test]
    fn status_bar_clock_ticks_settle_in_one_frame_without_spring_storms() {
        let mut bar = make_test_bar(1, false, BarBackgroundMode::Opaque);
        let dispatcher = ShellDispatcher::noop();

        // Settle initial mount + `on_layout` delivery.
        let _ = bar.step_frame(0.0, &dispatcher).expect("initial frame");
        if bar.needs_frame() {
            let _ = bar
                .step_frame(1.0 / 60.0, &dispatcher)
                .expect("layout settle");
        }
        assert!(
            !bar.needs_frame(),
            "settled idle status bar must not request continuous frames"
        );

        let output = OutputInfo::new(1, "DP-1", 1440.0, 900.0, 1.0, 60_000);
        for (sec, time_seconds) in ["14:50:11", "14:50:18", "14:50:20", "14:50:49"]
            .into_iter()
            .enumerate()
        {
            let mut snap = (*demo_snapshot(1, false, BarBackgroundMode::Opaque)).clone();
            snap.clock.time_seconds = time_seconds.to_owned();
            snap.clock.unix_seconds += i64::try_from(sec + 1).unwrap_or(1);
            let ctx = SurfaceContext::new(
                bar_panel_id(&output.connector_name),
                Arc::new(snap),
                Some(output.clone()),
                (1440.0, 30.0),
                1.0,
                true,
            );
            bar.on_context(&ctx);
            let meta = bar
                .step_frame(1.0 / 60.0, &dispatcher)
                .expect("clock tick frame")
                .expect("clock tick must commit one frame");
            assert!(
                !meta.wants_next_frame,
                "clock tick `{time_seconds}` must settle immediately without triggering a multi-frame layout spring"
            );
            assert!(
                !bar.needs_frame(),
                "status bar must return to idle immediately after clock tick `{time_seconds}`"
            );
        }
    }

    #[test]
    fn status_bar_honors_floating_margins_and_scrollbar_hover_width_config() {
        let mut snap = (*demo_snapshot(1, true, BarBackgroundMode::Opaque)).clone();
        snap.config.bar.floating = true;
        snap.config.bar.floating_margin_x = 24.0;
        snap.config.bar.floating_margin_y = 14.0;
        snap.config.scrollbars.expand_on_hover = true;
        snap.config.scrollbars.hover_width = 16;

        let output = OutputInfo::new(1, "DP-1", 1920.0, 1080.0, 1.0, 60_000);
        let ctx = SurfaceContext::new(
            bar_panel_id(&output.connector_name),
            Arc::new(snap.clone()),
            Some(output.clone()),
            (1872.0, 30.0),
            1.0,
            true,
        );
        let mut state = StatusBarState::new(ctx);
        assert_eq!(state.look.scrollbar_hover_width, Some(16.0));
        let rect = state.desired_geometry((1920.0, 1080.0), true);
        assert!((rect.x - 24.0).abs() < 0.01);
        assert!((rect.y - 14.0).abs() < 0.01);
        assert!((rect.width - (1920.0 - 48.0)).abs() < 0.01);

        // Disabling expand_on_hover clears scrollbar_hover_width on sync_context.
        snap.config.scrollbars.expand_on_hover = false;
        let next_ctx = SurfaceContext::new(
            bar_panel_id(&output.connector_name),
            Arc::new(snap),
            Some(output),
            (1872.0, 30.0),
            1.0,
            true,
        );
        let _ = state.sync_context(&next_ctx);
        assert_eq!(state.look.scrollbar_hover_width, None);
    }

    #[test]
    fn status_bar_captures_real_anchors_and_emits_hover_tooltips() {
        let anchors = Arc::new(BarAnchorRegistry::new());
        let output = OutputInfo::new(42, "DP-1", 1440.0, 900.0, 1.0, 60_000);
        let mut snap = (*demo_snapshot(1, false, BarBackgroundMode::Opaque)).clone();
        snap.config.bar.position = BarEdge::Bottom;
        let ctx = SurfaceContext::new(
            bar_panel_id(&output.connector_name),
            Arc::new(snap),
            Some(output.clone()),
            (1440.0, BAR_HEIGHT),
            1.0,
            true,
        );

        let mut bar = StatusBar::for_output(&output)
            .with_bar_anchors(Arc::clone(&anchors))
            .with_shell_fonts(embedded_shell_fonts())
            .into_rune_component(ctx)
            .expect("create status bar");
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);

        // Settle layout + on_layout callbacks.
        let _ = bar.step_frame(0.0, &dispatcher).expect("frame 1");
        bar.cpu_runtime_mut().mark_dirty();
        let _ = bar.step_frame(1.0 / 60.0, &dispatcher).expect("frame 2");

        // All built-in controls must record real translated bottom-edge anchors (y >= 870.0).
        for key in [
            "bar-launcher-btn",
            "bar-ws-1",
            "bar-ws-2",
            "bar-ws-3",
            "bar-clock",
        ] {
            let entry = anchors
                .get(Some("DP-1"), Some(42), key)
                .unwrap_or_else(|| panic!("expected BarAnchorRegistry entry for `{key}`"));
            assert!(
                entry.rect.width > 10.0 && entry.rect.height > 10.0,
                "anchor `{key}` must not be dummy [0,0,1,1]: {:?}",
                entry.rect
            );
            assert!(
                entry.rect.y >= 865.0,
                "bottom bar anchor `{key}` must be translated to bottom output coordinates: {:?}",
                entry.rect
            );
        }
        assert!(
            anchors
                .get(Some("DP-1"), Some(42), "bar-layout-chip")
                .is_none(),
            "bar-layout-chip must not be registered in BarAnchorRegistry"
        );
        assert!(
            anchors
                .get(Some("DP-1"), Some(42), "bar-window-count")
                .is_none(),
            "bar-window-count must not be registered in BarAnchorRegistry"
        );

        let hover_expect =
            |bar: &mut RunePanelComponent<StatusBarState>, key: &str, expected_text: &str| {
                let local = bar
                    .cpu_runtime()
                    .runtime()
                    .state
                    .layout_rect(key)
                    .unwrap_or_else(|| panic!("missing layout rect for `{key}`"));
                bar.on_pointer_move(local.x + local.width * 0.5, local.y + local.height * 0.5);
                let _ = bar.step_frame(1.0 / 60.0, &dispatcher).expect("hover step");
                let mut found = None;
                while let Ok(action) = rx.try_recv() {
                    if let ShellAction::ShowTooltip {
                        owner,
                        text,
                        anchor_rect,
                        monitor_name,
                        monitor_global_id,
                        is_panel,
                    } = action
                    {
                        found = Some((
                            owner,
                            text,
                            anchor_rect,
                            monitor_name,
                            monitor_global_id,
                            is_panel,
                        ));
                    }
                }
                let (owner, text, anchor_rect, mon_name, mon_gid, is_panel) =
                    found.unwrap_or_else(|| panic!("expected ShowTooltip on hover for `{key}`"));
                assert_eq!(owner, key);
                assert_eq!(text, expected_text);
                assert_eq!(mon_name.as_deref(), Some("DP-1"));
                assert_eq!(mon_gid, Some(42));
                assert!(!is_panel);
                let rect = anchor_rect.expect("ShowTooltip must carry real anchor_rect");
                assert!(rect.width > 10.0 && rect.height > 10.0 && rect.y >= 865.0);
                rect
            };

        let launcher_rect = hover_expect(&mut bar, "bar-launcher-btn", "Start Menu (Mod+Space)");
        let ws1_rect = hover_expect(
            &mut bar,
            "bar-ws-1",
            "Workspace 1 (dwindle) — Click to cycle layout",
        );
        let ws2_rect = hover_expect(&mut bar, "bar-ws-2", "Workspace 2 (0 windows)");
        let ws3_rect = hover_expect(&mut bar, "bar-ws-3", "Workspace 3 (1 window)");

        // Distinct buttons must have distinct horizontal anchor positions.
        assert!(launcher_rect.x < ws1_rect.x);
        assert!(ws1_rect.x < ws2_rect.x);
        assert!(ws2_rect.x < ws3_rect.x);

        // Moving pointer off the bar emits HideTooltip for the last hovered owner.
        bar.on_pointer_leave();
        let _ = bar.step_frame(1.0 / 60.0, &dispatcher).expect("leave step");
        let mut saw_hide = false;
        while let Ok(action) = rx.try_recv() {
            if action
                == (ShellAction::HideTooltip {
                    owner: Some("bar-ws-3".to_owned()),
                })
            {
                saw_hide = true;
            }
        }
        assert!(saw_hide, "pointer leave must emit HideTooltip for bar-ws-3");
    }

    #[test]
    fn status_bar_edge_switch_retranslates_anchors_and_tooltips_without_relayout() {
        let anchors = Arc::new(BarAnchorRegistry::new());
        let output = OutputInfo::new(42, "DP-1", 1440.0, 900.0, 1.0, 60_000);
        let mut snap = (*demo_snapshot(1, false, BarBackgroundMode::Opaque)).clone();
        snap.config.bar.position = BarEdge::Top;
        let top_ctx = SurfaceContext::new(
            bar_panel_id(&output.connector_name),
            Arc::new(snap.clone()),
            Some(output.clone()),
            (1440.0, BAR_HEIGHT),
            1.0,
            true,
        );

        let mut bar = StatusBar::for_output(&output)
            .with_bar_anchors(Arc::clone(&anchors))
            .with_shell_fonts(embedded_shell_fonts())
            .into_rune_component(top_ctx)
            .expect("create top status bar");
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);

        // Settle layout on Top edge.
        let _ = bar.step_frame(0.0, &dispatcher).expect("frame 1");
        bar.cpu_runtime_mut().mark_dirty();
        let _ = bar.step_frame(1.0 / 60.0, &dispatcher).expect("frame 2");

        let top_entry = anchors
            .get(Some("DP-1"), Some(42), "bar-launcher-btn")
            .expect("top launcher anchor");
        assert!(
            top_entry.rect.y.abs() < 1.0,
            "top bar anchor must start near y=0: {:?}",
            top_entry.rect
        );

        // Switch BarEdge::Top -> BarEdge::Bottom with identical panel-local dimensions so Rune
        // does not re-fire `on_layout` for unchanged controls.
        snap.config.bar.position = BarEdge::Bottom;
        let bottom_ctx = SurfaceContext::new(
            bar_panel_id(&output.connector_name),
            Arc::new(snap),
            Some(output),
            (1440.0, BAR_HEIGHT),
            1.0,
            true,
        );
        bar.on_context(&bottom_ctx);
        let _ = bar
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("step after edge switch");

        // BarAnchorRegistry must be immediately re-translated to Bottom coordinates.
        let bottom_entry = anchors
            .get(Some("DP-1"), Some(42), "bar-launcher-btn")
            .expect("bottom launcher anchor");
        assert!(
            bottom_entry.rect.y >= 865.0,
            "sync_context must re-translate BarAnchorRegistry to bottom edge: {:?}",
            bottom_entry.rect
        );

        // Hovering bar-launcher-btn must immediately emit Bottom-translated anchor_rect.
        let local = bar
            .cpu_runtime()
            .runtime()
            .state
            .layout_rect("bar-launcher-btn")
            .expect("local launcher rect");
        bar.on_pointer_move(local.x + local.width * 0.5, local.y + local.height * 0.5);
        let _ = bar.step_frame(1.0 / 60.0, &dispatcher).expect("hover step");
        let mut hovered_rect = None;
        while let Ok(action) = rx.try_recv() {
            if let ShellAction::ShowTooltip {
                owner, anchor_rect, ..
            } = action
                && owner == "bar-launcher-btn"
            {
                hovered_rect = anchor_rect;
            }
        }
        let rect = hovered_rect.expect("ShowTooltip must carry translated anchor_rect");
        assert!(
            rect.y >= 865.0,
            "hover ShowTooltip must use updated Bottom edge coordinates: {rect:?}"
        );
    }

    #[test]
    fn status_bar_shell_component_preserves_tooltip_anchors_across_rebuilds_without_registry() {
        let output = OutputInfo::new(7, "eDP-1", 1440.0, 900.0, 1.0, 60_000);
        let mut snap = (*demo_snapshot(1, false, BarBackgroundMode::Opaque)).clone();
        snap.config.bar.position = BarEdge::Top;
        let ctx = SurfaceContext::new(
            bar_panel_id(&output.connector_name),
            Arc::new(snap.clone()),
            Some(output.clone()),
            (1440.0, BAR_HEIGHT),
            1.0,
            true,
        );

        // Mount StatusBar as a ShellComponent with bar_anchors: None.
        let bar = StatusBar::for_output(&output);
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        let mut driver =
            kylver_shell_core::ComponentPanelDriver::new(Box::new(bar), ctx, dispatcher.clone())
                .expect("mount StatusBar ShellComponent");

        // Frame 1 & 2 capture initial panel-local rects.
        let _ = driver.step_frame(0.0, &dispatcher).expect("frame 1");
        let _ = driver.step_frame(1.0 / 60.0, &dispatcher).expect("frame 2");

        // Trigger a Frame 3 rebuild (e.g. 1 Hz clock tick) where panel-local rects do not move.
        snap.clock.time_seconds = "12:34:57".to_owned();
        let tick_ctx = SurfaceContext::new(
            bar_panel_id(&output.connector_name),
            Arc::new(snap.clone()),
            Some(output.clone()),
            (1440.0, BAR_HEIGHT),
            1.0,
            true,
        );
        driver.on_context(&tick_ctx);
        let _ = driver
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("frame 3 clock rebuild");

        // Hover over the leftmost launcher button: must still emit Some(anchor_rect) even without
        // BarAnchorRegistry attached.
        driver.on_pointer_move(18.0, 15.0);
        let _ = driver
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("hover frame after rebuild");
        let mut top_rect = None;
        while let Ok(action) = rx.try_recv() {
            if let ShellAction::ShowTooltip {
                owner, anchor_rect, ..
            } = action
                && owner == "bar-launcher-btn"
            {
                top_rect = anchor_rect;
            }
        }
        let rect = top_rect
            .expect("ShellComponent StatusBar must preserve anchor_rect across rebuilds even when bar_anchors is None");
        assert!(
            rect.width > 10.0 && rect.height > 10.0 && rect.y.abs() < 1.0,
            "expected valid top-edge launcher rect: {rect:?}"
        );

        // Now switch BarEdge::Top -> BarEdge::Bottom and hover again without relayout: must
        // dynamically re-translate the persisted panel-local rect to bottom coordinates.
        driver.on_pointer_leave();
        let _ = driver.step_frame(1.0 / 60.0, &dispatcher).expect("leave");
        snap.config.bar.position = BarEdge::Bottom;
        let bottom_ctx = SurfaceContext::new(
            bar_panel_id(&output.connector_name),
            Arc::new(snap),
            Some(output),
            (1440.0, BAR_HEIGHT),
            1.0,
            true,
        );
        driver.on_context(&bottom_ctx);
        let _ = driver
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("bottom rebuild");

        while rx.try_recv().is_ok() {}
        driver.on_pointer_move(18.0, 15.0);
        let _ = driver
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("bottom hover");
        let mut bottom_rect = None;
        while let Ok(action) = rx.try_recv() {
            if let ShellAction::ShowTooltip {
                owner, anchor_rect, ..
            } = action
                && owner == "bar-launcher-btn"
            {
                bottom_rect = anchor_rect;
            }
        }
        let bottom =
            bottom_rect.expect("ShellComponent StatusBar must emit anchor_rect after edge switch");
        assert!(
            bottom.y >= 865.0,
            "ShellComponent StatusBar must dynamically re-translate to Bottom edge: {bottom:?}"
        );
    }

    #[test]
    fn stashed_window_does_not_create_phantom_workspace_pill_or_inflate_window_count() {
        let snap = KylverCompositorSnapshot::from_protocol(CompositorSnapshot {
            wayland_display: "wayland-bar-stash-test".to_owned(),
            active_workspace: 1,
            active_layout: "kylver.master".to_owned(),
            focused_window_id: Some(10),
            workspaces: vec![WorkspaceSnapshot {
                id: 1,
                name: "1".to_owned(),
                layout_id: "kylver.master".to_owned(),
                window_count: 1,
                active: true,
                urgent: false,
            }],
            windows: vec![
                WindowSummary {
                    id: 10,
                    app_id: "foot".to_owned(),
                    title: "Active".to_owned(),
                    workspace_id: 1,
                    focused: true,
                    geometry: [0, 32, 1280, 868],
                    ..WindowSummary::default()
                },
                WindowSummary {
                    id: 20,
                    app_id: "firefox".to_owned(),
                    title: "Stashed WS 2".to_owned(),
                    workspace_id: 2,
                    stashed: true,
                    suspend_state: "process_frozen".to_owned(),
                    geometry: [0, 32, 1280, 868],
                    ..WindowSummary::default()
                },
                WindowSummary {
                    id: 21,
                    app_id: "code".to_owned(),
                    title: "Stashed WS 1".to_owned(),
                    workspace_id: 1,
                    stashed: true,
                    suspend_state: "wayland_suspended".to_owned(),
                    geometry: [0, 32, 1280, 868],
                    ..WindowSummary::default()
                },
            ],
            ..CompositorSnapshot::default()
        });

        let pills = build_workspace_slots(&snap, 1);
        assert!(
            pills.iter().all(|p| p.id != 2),
            "stashed window on WS 2 must not create a phantom occupied WS 2 pill: {pills:?}"
        );
        let ws1 = pills.iter().find(|p| p.id == 1).expect("WS 1 pill");
        assert_eq!(
            ws1.window_count, 1,
            "stashed window on WS 1 must not inflate WS 1 window_count"
        );
    }

    #[test]
    fn floating_indicator_renders_cleanly_without_layout_chip_or_window_count_pill() {
        let anchors = Arc::new(BarAnchorRegistry::new());
        let output = OutputInfo::new(9, "DP-1", 1440.0, 900.0, 1.0, 60_000);
        let snap = demo_snapshot(1, true, BarBackgroundMode::Opaque);
        let ctx = SurfaceContext::new(
            bar_panel_id(&output.connector_name),
            snap,
            Some(output.clone()),
            (1440.0, BAR_HEIGHT),
            1.0,
            true,
        );
        let mut bar = StatusBar::for_output(&output)
            .with_bar_anchors(Arc::clone(&anchors))
            .with_shell_fonts(embedded_shell_fonts())
            .into_rune_component(ctx)
            .expect("create floating-window status bar");
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);

        // Step frames to lay out widgets without panicking when right starts empty.
        let _ = bar.step_frame(0.0, &dispatcher).expect("frame 1");
        bar.cpu_runtime_mut().mark_dirty();
        let _ = bar.step_frame(1.0 / 60.0, &dispatcher).expect("frame 2");

        // Neither layout chip nor window count pill may be present.
        assert!(
            bar.cpu_runtime()
                .runtime()
                .state
                .layout_rect("bar-layout-chip")
                .is_none()
        );
        assert!(
            bar.cpu_runtime()
                .runtime()
                .state
                .layout_rect("bar-window-count")
                .is_none()
        );
        assert!(
            anchors
                .get(Some("DP-1"), Some(9), "bar-layout-chip")
                .is_none()
        );
        assert!(
            anchors
                .get(Some("DP-1"), Some(9), "bar-window-count")
                .is_none()
        );

        // Floating indicator badge must be laid out at the start of the right zone.
        let float_anchor = anchors
            .get(Some("DP-1"), Some(9), "bar-floating-indicator")
            .expect("bar-floating-indicator anchor must be recorded");
        assert_eq!(float_anchor.section, BarSection::Right);
        assert_eq!(float_anchor.order, 0);
        assert!(
            float_anchor.rect.width > 10.0 && float_anchor.rect.height > 10.0,
            "floating indicator anchor must have positive dimensions: {:?}",
            float_anchor.rect
        );

        // Clicking the floating badge dispatches ToggleFloat for the focused window (77).
        click_rect_center(&mut bar, "bar-floating-indicator", &dispatcher);
        assert_eq!(next_non_tooltip_action(&rx), ShellAction::ToggleFloat(77));

        // Vertical edge with a focused floating window also renders cleanly without panicking.
        let v_snap = demo_snapshot(1, true, BarBackgroundMode::Opaque);
        let v_ctx = SurfaceContext::new(
            bar_panel_id(&output.connector_name),
            v_snap,
            Some(output.clone()),
            (32.0, 900.0),
            1.0,
            true,
        );
        let mut v_bar = StatusBar::for_output(&output)
            .with_edge(BarEdge::Left)
            .with_shell_fonts(embedded_shell_fonts())
            .into_rune_component(v_ctx)
            .expect("create vertical floating-window status bar");
        let _ = v_bar.step_frame(0.0, &dispatcher).expect("v frame 1");
        v_bar.cpu_runtime_mut().mark_dirty();
        let _ = v_bar
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("v frame 2");
        assert!(
            v_bar
                .cpu_runtime()
                .runtime()
                .state
                .layout_rect("bar-floating-indicator")
                .is_some(),
            "vertical bar must render floating indicator when focused window is floating"
        );
        assert!(
            v_bar
                .cpu_runtime()
                .runtime()
                .state
                .layout_rect("bar-layout-chip")
                .is_none()
        );
        assert!(
            v_bar
                .cpu_runtime()
                .runtime()
                .state
                .layout_rect("bar-window-count")
                .is_none()
        );

        // Non-floating focused window omits bar-floating-indicator as well as the removed pills.
        let mut tiled_bar = make_test_bar(1, false, BarBackgroundMode::Opaque);
        let _ = tiled_bar.step_frame(0.0, &dispatcher).expect("t frame 1");
        tiled_bar.cpu_runtime_mut().mark_dirty();
        let _ = tiled_bar
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("t frame 2");
        assert!(
            tiled_bar
                .cpu_runtime()
                .runtime()
                .state
                .layout_rect("bar-floating-indicator")
                .is_none()
        );
        assert!(
            tiled_bar
                .cpu_runtime()
                .runtime()
                .state
                .layout_rect("bar-layout-chip")
                .is_none()
        );
        assert!(
            tiled_bar
                .cpu_runtime()
                .runtime()
                .state
                .layout_rect("bar-window-count")
                .is_none()
        );
    }

    #[test]
    fn transparent_and_glassy_status_bar_keep_foreground_opaque_and_background_accurate() {
        let (tx, _rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);

        // Baseline Opaque bar foreground glyph alphas (primary text like clock/occupied workspace
        // has alpha 1.0, while intentionally muted empty workspace numbers use 0.72).
        let mut opaque_bar = make_test_bar(1, false, BarBackgroundMode::Opaque);
        let _ = opaque_bar
            .step_frame(0.0, &dispatcher)
            .expect("step opaque bar")
            .expect("opaque bar commit");
        let opaque_glyph_alphas: Vec<f32> = opaque_bar
            .cpu_runtime()
            .instances()
            .iter()
            .filter(|inst| inst.params[1] == rune::render::KIND_GLYPH)
            .map(|inst| inst.fill[3])
            .collect();
        assert!(
            opaque_glyph_alphas.iter().any(|&a| (a - 1.0).abs() < 1e-4),
            "opaque baseline must include 100% opaque foreground glyphs"
        );

        // 1. Transparent bar: glass spec emits blur_px=0, opacity_u8=255; background rect has
        //    alpha == 0 (or is elided by Rune), while EVERY foreground glyph keeps the exact same
        //    full opacity as Opaque (including 100% opaque primary clock/workspace glyphs).
        let mut trans_bar = make_test_bar(1, false, BarBackgroundMode::Transparent);
        let trans_meta = trans_bar
            .step_frame(0.0, &dispatcher)
            .expect("step transparent bar")
            .expect("transparent bar commit");
        assert_eq!(trans_meta.glass.blur_px, 0);
        assert_eq!(trans_meta.glass.opacity_u8, u8::MAX);
        assert_eq!(trans_bar.glass_spec().blur_px, 0);
        assert_eq!(trans_bar.glass_spec().opacity_u8, u8::MAX);

        let trans_instances = trans_bar.cpu_runtime().instances();
        let bar_bg_rect = trans_instances.iter().find(|inst| {
            inst.params[1] == rune::render::KIND_RECT
                && inst.rect[2] >= 1400.0
                && inst.rect[3] >= BAR_HEIGHT - 1.0
        });
        if let Some(bg) = bar_bg_rect {
            assert!(
                bg.fill[3] <= f32::EPSILON,
                "transparent bar background rect must have alpha 0, got {}",
                bg.fill[3]
            );
        }
        let trans_glyph_alphas: Vec<f32> = trans_instances
            .iter()
            .filter(|inst| inst.params[1] == rune::render::KIND_GLYPH)
            .map(|inst| inst.fill[3])
            .collect();
        assert_eq!(
            trans_glyph_alphas, opaque_glyph_alphas,
            "transparent bar foreground glyph alphas must match opaque baseline without attenuation"
        );
        assert!(
            trans_glyph_alphas.iter().any(|&a| (a - 1.0).abs() < 1e-4),
            "transparent bar must keep primary foreground glyphs 100% opaque (alpha 1.0)"
        );

        // 2. Glassy bar: glass spec emits blur_px > 0 and 0 < opacity_u8 < 255; background rect
        //    is translucent matching `glass_alpha` (no double attenuation), while EVERY foreground
        //    glyph keeps its exact un-attenuated opacity.
        let mut glassy_bar = make_test_bar(1, false, BarBackgroundMode::Glassy);
        let glassy_meta = glassy_bar
            .step_frame(0.0, &dispatcher)
            .expect("step glassy bar")
            .expect("glassy bar commit");
        assert!(glassy_meta.glass.blur_px > 0);
        assert!(glassy_meta.glass.opacity_u8 > 0 && glassy_meta.glass.opacity_u8 < u8::MAX);

        let glassy_instances = glassy_bar.cpu_runtime().instances();
        let glassy_bg = glassy_instances
            .iter()
            .find(|inst| {
                inst.params[1] == rune::render::KIND_RECT
                    && inst.rect[2] >= 1400.0
                    && inst.rect[3] >= BAR_HEIGHT - 1.0
                    && inst.fill[3] > 0.0
            })
            .expect("glassy bar must emit translucent background rect");
        assert!(
            glassy_bg.fill[3] >= 0.40 && glassy_bg.fill[3] <= 0.92,
            "glassy bar background fill must stay translucent in [0.40, 0.92], got {}",
            glassy_bg.fill[3]
        );
        let glassy_glyph_alphas: Vec<f32> = glassy_instances
            .iter()
            .filter(|inst| inst.params[1] == rune::render::KIND_GLYPH)
            .map(|inst| inst.fill[3])
            .collect();
        assert_eq!(
            glassy_glyph_alphas, opaque_glyph_alphas,
            "glassy bar foreground glyph alphas must match opaque baseline without attenuation"
        );
    }

    #[test]
    fn status_bar_live_updates_font_families_on_theme_change() {
        let mut bar = make_test_bar(1, false, BarBackgroundMode::Opaque);
        let (tx, _rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);

        let (init_sans, init_mono) = bar.cpu_runtime().runtime().state.resolved_font_families();
        assert!(init_sans.contains(DEFAULT_UI_FONT_FAMILY));
        assert!(init_mono.contains(DEFAULT_MONO_FONT_FAMILY));

        let output = OutputInfo::new(1, "DP-1", 1440.0, 900.0, 1.0, 60_000);
        let mut next_snap = (*demo_snapshot(1, false, BarBackgroundMode::Opaque)).clone();
        next_snap.theme.tokens.typography.sans = "IBM Plex Sans".to_owned();
        next_snap.theme.tokens.typography.mono = "FiraCode Nerd Font".to_owned();
        next_snap.theme.revision += 1;
        let next_ctx = SurfaceContext::new(
            bar_panel_id(&output.connector_name),
            Arc::new(next_snap),
            Some(output),
            (1440.0, BAR_HEIGHT),
            1.0,
            true,
        );

        bar.on_context(&next_ctx);
        let _ = bar
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("step bar after live font change");

        let (updated_sans, updated_mono) =
            bar.cpu_runtime().runtime().state.resolved_font_families();
        assert!(
            updated_sans.contains("IBM Plex Sans"),
            "StatusBar must live-propagate custom sans font: {updated_sans}"
        );
        assert!(
            updated_mono.contains("FiraCode Nerd Font"),
            "StatusBar must live-propagate custom mono font: {updated_mono}"
        );

        // ShellComponent adapter must also report dynamic glass_spec and font_families.
        let comp = StatusBar::new().with_shell_fonts(embedded_shell_fonts());
        let (comp_sans, comp_mono) = comp
            .font_families(&next_ctx)
            .expect("ShellComponent StatusBar font_families");
        assert!(comp_sans.contains("IBM Plex Sans"));
        assert!(comp_mono.contains("FiraCode Nerd Font"));
        assert_eq!(comp.glass_spec(&next_ctx).blur_px, 0);
        assert_eq!(comp.glass_spec(&next_ctx).opacity_u8, u8::MAX);
    }

    #[test]
    fn status_bar_live_updates_workspace_strip_on_config_workspace_count_change() {
        let mut bar = make_test_bar(1, false, BarBackgroundMode::Opaque);
        let (tx, _rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        let output = OutputInfo::new(1, "DP-1", 1440.0, 900.0, 1.0, 60_000);

        let _ = bar
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("initial step");
        assert_eq!(
            bar.cpu_runtime().runtime().state.effective_min_workspaces(),
            5
        );
        assert!(bar.cpu_runtime().runtime().find("bar-ws-5").is_some());
        assert!(bar.cpu_runtime().runtime().find("bar-ws-8").is_none());

        // Raise ShellConfig.workspace_count to 8 -> bar-ws-8 appears live.
        let mut snap8 = (*demo_snapshot(1, false, BarBackgroundMode::Opaque)).clone();
        snap8.config.workspace_count = 8;
        let ctx8 = SurfaceContext::new(
            bar_panel_id(&output.connector_name),
            Arc::new(snap8),
            Some(output.clone()),
            (1440.0, BAR_HEIGHT),
            1.0,
            true,
        );
        bar.on_context(&ctx8);
        let _ = bar
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("step after workspace_count = 8");
        assert_eq!(
            bar.cpu_runtime().runtime().state.effective_min_workspaces(),
            8
        );
        for id in 1..=8 {
            assert!(
                bar.cpu_runtime()
                    .runtime()
                    .find(&format!("bar-ws-{id}"))
                    .is_some(),
                "expected bar-ws-{id} when workspace_count = 8"
            );
        }

        // Lower ShellConfig.workspace_count to 3 with an occupied window on workspace 7 ->
        // shows 1..=3 plus occupied workspace 7 (never hides occupied workspaces).
        let mut snap3 = (*demo_snapshot(1, false, BarBackgroundMode::Opaque)).clone();
        snap3.config.workspace_count = 3;
        let mut raw_comp = snap3.compositor.raw().clone();
        raw_comp.workspaces.push(WorkspaceSnapshot {
            id: 7,
            name: "7".to_owned(),
            layout_id: "master".to_owned(),
            window_count: 1,
            active: false,
            urgent: false,
        });
        snap3.compositor = KylverCompositorSnapshot::from_protocol(raw_comp);
        let ctx3 = SurfaceContext::new(
            bar_panel_id(&output.connector_name),
            Arc::new(snap3),
            Some(output),
            (1440.0, BAR_HEIGHT),
            1.0,
            true,
        );
        bar.on_context(&ctx3);
        let _ = bar
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("step after workspace_count = 3");
        assert_eq!(
            bar.cpu_runtime().runtime().state.effective_min_workspaces(),
            3
        );
        assert!(bar.cpu_runtime().runtime().find("bar-ws-3").is_some());
        assert!(bar.cpu_runtime().runtime().find("bar-ws-4").is_none());
        assert!(bar.cpu_runtime().runtime().find("bar-ws-7").is_some());
    }
}
