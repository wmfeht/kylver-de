// SPDX-License-Identifier: MIT

//! Luau status bar extension composer ([`LuauBarExtensions`]) and standalone 5-zone
//! [`LuauStatusBar`] component.
//!
//! - [`LuauBarExtensions::right_indicators_hook`] mounts active [`ExtensionKind::Bar`] Luau
//!   extensions seamlessly into the right zone of [`crate::bar::StatusBar`] (capturing widget
//!   bounds into [`BarAnchorRegistry`] for anchored popup panels), and returns an empty `Vec`
//!   when no extensions are loaded so built-in Rust bar chrome works unchanged.
//! - [`LuauStatusBar`] provides a standalone [`ShellComponent`] that composes Luau bar
//!   extensions across all 5 bar zones (`left`, `center-begin`, `center`, `center-end`, `right`),
//!   falling back gracefully to [`crate::bar::StatusBar`] when no bar extensions are active.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::bar::chrome::BarMetrics;
use crate::bar::overflow::BarOverflowRegistry;
use crate::bar::status_bar::{
    BAR_HEIGHT, RightIndicatorsHook, StatusBar, StatusBarState, ZoneIndicatorsHook, bar_panel_id,
};
use crate::luau_renderer::{
    ExtensionActionSink, LuauActionSink, LuauHostTarget, RenderViewCtx, ScaledImagePool,
    TooltipAnchorCache, default_image_cache, render_view_node_for,
};
use kylver_kit::look::KylverLook;
use kylver_luau::{
    DEFAULT_BAR_RENDER_WAIT, ExtensionKind, ExtensionManager, ExtensionStatus, ManifestSource,
    MonitorCtx, ViewNode,
};
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::{BarLayoutConfig, BarZone, ServiceSlice};
use kylver_shell_core::{
    BarAnchorRegistry, BarEdge, BarSection, BarWidgetAnchor, LogicalRect, OutputInfo,
    PopupCoordinator, ShellComponent, ShellDispatcher, SurfaceContext,
    translate_bar_rect_to_monitor_with_bleed,
};
use rune::{El, el};

mod layout_plan;
mod surface;

use layout_plan::{LayoutPlanState, ZoneBatchParams};

/// Slices subscribed to by [`LuauStatusBar`] so bar extensions refresh on any relevant state update.
pub const LUAU_BAR_SLICES: &[ServiceSlice] = &ServiceSlice::ALL;

#[derive(Debug, Clone)]
struct CachedBarExtMeta {
    id: String,
    source: ManifestSource,
    section: BarSection,
    priority: i64,
}

/// Composes active [`ExtensionKind::Bar`] Luau extensions into either [`crate::bar::StatusBar`]
/// via [`Self::right_indicators_hook`] or a standalone [`LuauStatusBar`].
#[derive(Clone)]
pub struct LuauBarExtensions {
    bar_key: Arc<str>,
    extensions: Arc<Mutex<ExtensionManager>>,
    bar_meta_cache: Arc<Mutex<Vec<CachedBarExtMeta>>>,
    bar_anchors: Arc<BarAnchorRegistry>,
    popups: Arc<Mutex<Option<Arc<Mutex<PopupCoordinator>>>>>,
    overflow: BarOverflowRegistry,
    layout_state: Arc<Mutex<LayoutPlanState>>,
    tooltip_anchors: Arc<TooltipAnchorCache>,
    image_pool: Arc<ScaledImagePool>,
    last_nodes: Arc<Mutex<HashMap<(String, String), ViewNode>>>,
    render_wait: Duration,
    dispatcher: ShellDispatcher,
    output_local_layout: bool,
}

impl std::fmt::Debug for LuauBarExtensions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LuauBarExtensions")
            .field("has_bar_extensions", &self.has_bar_extensions())
            .finish_non_exhaustive()
    }
}

impl LuauBarExtensions {
    /// Creates a new [`LuauBarExtensions`] composer wired to `extensions`, `bar_anchors`, and
    /// `dispatcher`.
    #[must_use]
    pub fn new(
        extensions: Arc<Mutex<ExtensionManager>>,
        bar_anchors: Arc<BarAnchorRegistry>,
        dispatcher: ShellDispatcher,
    ) -> Self {
        let composer = Self {
            bar_key: "status-bar-root".into(),
            extensions,
            bar_meta_cache: Arc::new(Mutex::new(Vec::new())),
            bar_anchors,
            popups: Arc::new(Mutex::new(None)),
            overflow: BarOverflowRegistry::new(),
            layout_state: Arc::new(Mutex::new(LayoutPlanState::default())),
            tooltip_anchors: Arc::new(TooltipAnchorCache::for_bar(dispatcher.clone())),
            image_pool: default_image_cache(),
            last_nodes: Arc::new(Mutex::new(HashMap::new())),
            render_wait: DEFAULT_BAR_RENDER_WAIT,
            dispatcher,
            output_local_layout: false,
        };
        let _ = composer.active_bar_meta();
        composer
    }

    #[must_use]
    pub fn with_popups(self, popups: Arc<Mutex<PopupCoordinator>>) -> Self {
        *self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(popups);
        self
    }

    #[must_use]
    pub fn overflow_registry(&self) -> BarOverflowRegistry {
        self.overflow.clone()
    }

    /// Overrides the maximum time the UI thread waits for a dirty bar widget render before
    /// falling back to stale/last-good output while the worker completes in the background.
    #[must_use]
    pub const fn with_render_wait(mut self, wait: Duration) -> Self {
        self.render_wait = wait;
        self
    }

    fn active_bar_meta(&self) -> Vec<CachedBarExtMeta> {
        let mgr = match self.extensions.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                return self
                    .bar_meta_cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
            }
        };
        let meta: Vec<CachedBarExtMeta> = mgr
            .list_extensions()
            .into_iter()
            .filter(|ext| {
                ext.status == ExtensionStatus::Active && ext.manifest.has_kind(ExtensionKind::Bar)
            })
            .map(|ext| CachedBarExtMeta {
                section: resolve_extension_section(&ext.manifest.defaults),
                priority: ext
                    .manifest
                    .defaults
                    .get("priority")
                    .and_then(serde_json::Value::as_i64)
                    .unwrap_or(0),
                id: ext.id,
                source: ext.source,
            })
            .collect();
        *self
            .bar_meta_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = meta.clone();
        meta
    }

    /// Returns `true` if at least one active [`ExtensionKind::Bar`] extension is currently loaded.
    #[must_use]
    pub fn has_bar_extensions(&self) -> bool {
        !self.active_bar_meta().is_empty()
    }

    /// Returns active [`ExtensionKind::Bar`] extension IDs assigned to `section`, ordered by
    /// manifest priority and ID.
    #[must_use]
    pub fn extension_ids_for_section(&self, section: BarSection) -> Vec<String> {
        self.extension_ids_for_section_with_layout(section, None)
    }

    /// Returns active [`ExtensionKind::Bar`] extension IDs assigned to `section`, honoring an
    /// explicit [`BarLayoutConfig`] when provided (filtering out unlisted widgets and preserving
    /// configured zone order).
    ///
    /// When `layout` is `None`, bundled `kylver.*` widgets are placed using
    /// [`BarLayoutConfig::default_bundled`] (excluding opt-in bundled widgets by default), while
    /// any user-installed or non-bundled custom bar extensions not listed in `default_bundled()`
    /// are appended in their manifest-declared `section` ordered by `(priority, id)`.
    #[must_use]
    pub fn extension_ids_for_section_with_layout(
        &self,
        section: BarSection,
        layout: Option<&BarLayoutConfig>,
    ) -> Vec<String> {
        let active_bar_exts = self.active_bar_meta();
        let active_bar_ids: HashSet<&str> =
            active_bar_exts.iter().map(|ext| ext.id.as_str()).collect();
        let zone = section_to_bar_zone(section);

        if let Some(layout_cfg) = layout {
            return layout_cfg
                .zone(zone)
                .iter()
                .filter(|id| active_bar_ids.contains(id.as_str()))
                .cloned()
                .collect();
        }

        let default_layout = BarLayoutConfig::default_bundled();
        let mut resolved: Vec<String> = default_layout
            .zone(zone)
            .iter()
            .filter(|id| active_bar_ids.contains(id.as_str()))
            .cloned()
            .collect();

        // Append any active user-installed or non-bundled custom bar extensions not already
        // placed by `default_bundled()`. Opt-in bundled `kylver.*` extensions are excluded unless
        // explicitly added to `bar.layout`.
        let mut custom_matches: Vec<(i64, String)> = active_bar_exts
            .into_iter()
            .filter(|ext| {
                default_layout.contains(&ext.id).is_none()
                    && kylver_services::is_bar_widget_mounted(
                        &ext.id,
                        ext.source == ManifestSource::Bundled,
                        None,
                    )
            })
            .filter(|ext| ext.section == section)
            .map(|ext| (ext.priority, ext.id))
            .collect();
        custom_matches.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        resolved.extend(custom_matches.into_iter().map(|(_, id)| id));
        resolved
    }

    /// Returns all active [`ExtensionKind::Bar`] extension IDs across every section.
    #[must_use]
    pub fn all_bar_extension_ids(&self) -> Vec<String> {
        self.all_bar_extension_ids_with_layout(None)
    }

    /// Returns all active [`ExtensionKind::Bar`] extension IDs across every zone, honoring an
    /// explicit [`BarLayoutConfig`] when provided or [`BarLayoutConfig::default_bundled`] plus
    /// non-bundled/user custom extensions when `layout` is `None`.
    #[must_use]
    pub fn all_bar_extension_ids_with_layout(
        &self,
        layout: Option<&BarLayoutConfig>,
    ) -> Vec<String> {
        let mut ordered = Vec::new();
        for zone in BarZone::ALL {
            let section = bar_zone_to_section(zone);
            ordered.extend(self.extension_ids_for_section_with_layout(section, layout));
        }
        ordered
    }

    /// Use when the bar shares a full-output Rune tree with the overlays.
    /// Its layout callbacks already include the bar surface origin.
    #[must_use]
    pub const fn with_output_local_layout(mut self) -> Self {
        self.output_local_layout = true;
        self
    }

    /// Builds a [`RightIndicatorsHook`] that renders active `right`-section Luau bar extensions
    /// inside [`crate::bar::StatusBar`]'s right zone (falling back to an empty `Vec` when no
    /// right-section extensions are loaded).
    #[must_use]
    pub fn right_indicators_hook(&self) -> RightIndicatorsHook {
        self.right_indicators_hook_for::<StatusBarState>()
    }

    /// Builds a [`RightIndicatorsHook`] targeting an arbitrary [`LuauHostTarget`] runtime state `S`
    /// (for example [`ComponentHost`](kylver_shell_core::ComponentHost) when hosting [`crate::bar::StatusBar`] via
    /// [`ShellComponent`]).
    #[must_use]
    pub fn right_indicators_hook_for<S: LuauHostTarget>(&self) -> RightIndicatorsHook {
        let composer = self.clone();
        Arc::new(
            move |ctx: &SurfaceContext, look: &KylverLook, edge: BarEdge, metrics: BarMetrics| {
                composer.render_section_for::<S>(ctx, look, edge, metrics, Some(BarSection::Right))
            },
        )
    }

    /// Builds a [`ZoneIndicatorsHook`] that renders active Luau bar extensions across all 5 zones
    /// (`Left`, `CenterBegin`, `Center`, `CenterEnd`, `Right`) inside [`crate::bar::StatusBar`],
    /// honoring `ShellConfig.bar.layout` when present and falling back to
    /// [`BarLayoutConfig::default_bundled`] (plus user/non-bundled custom extensions) when
    /// `bar.layout` is `None`.
    #[must_use]
    pub fn zone_indicators_hook(&self) -> ZoneIndicatorsHook {
        let composer = self.clone();
        Arc::new(
            move |ctx: &SurfaceContext,
                  look: &KylverLook,
                  edge: BarEdge,
                  metrics: BarMetrics,
                  section: BarSection| {
                composer.render_zone_batched::<StatusBarState>(
                    ZoneBatchParams {
                        ctx,
                        look,
                        edge,
                        metrics,
                        has_builtin_launcher: true,
                    },
                    section,
                )
            },
        )
    }

    fn section_render<'a>(
        &'a self,
        target: SectionTarget<'a>,
        filter_section: Option<BarSection>,
        action_sink: Arc<dyn LuauActionSink>,
    ) -> SectionRender<'a> {
        let SectionTarget {
            ctx,
            look,
            edge,
            metrics,
        } = target;
        let monitor_name = ctx.output_name().unwrap_or("primary").to_owned();
        let output_size = ctx.output_size();
        let monitor_gid = ctx.output.as_ref().map(|o| o.global_name);
        let floating = ctx.snapshot.config.bar.floating;
        let floating_margins = floating.then_some((
            ctx.snapshot.config.bar.floating_margin_x,
            ctx.snapshot.config.bar.floating_margin_y,
        ));
        let bar_thickness = metrics.bar_thickness(edge);
        let bleed_px = look.bar_shadow_bleed_px(
            floating,
            ctx.snapshot.config.bar.background == crate::BarBackgroundMode::Transparent,
        );
        SectionRender {
            composer: self,
            ctx,
            look,
            edge,
            metrics,
            filter_section,
            action_sink,
            monitor_name,
            output_size,
            monitor_gid,
            floating_margins,
            bar_thickness,
            bleed_px,
        }
    }

    /// Renders active bar extensions (either all sections when `filter_section == None` or a
    /// specific [`BarSection`]) targeting runtime state `S`.
    #[must_use]
    pub fn render_section_for<S: LuauHostTarget>(
        &self,
        ctx: &SurfaceContext,
        look: &KylverLook,
        edge: BarEdge,
        metrics: BarMetrics,
        filter_section: Option<BarSection>,
    ) -> Vec<El> {
        let layout = ctx.snapshot.config.bar.layout.as_ref();
        let ext_ids = match filter_section {
            Some(sec) => self.extension_ids_for_section_with_layout(sec, layout),
            None => self.all_bar_extension_ids_with_layout(layout),
        };
        if ext_ids.is_empty() {
            return Vec::new();
        }

        let action_sink: Arc<dyn LuauActionSink> = Arc::new(ExtensionActionSink::new(
            Arc::clone(&self.extensions),
            self.dispatcher.clone(),
        ));
        let section = self.section_render(
            SectionTarget {
                ctx,
                look,
                edge,
                metrics,
            },
            filter_section,
            action_sink,
        );
        let mut elements = Vec::with_capacity(ext_ids.len());
        for (order_idx, ext_id) in ext_ids.into_iter().enumerate() {
            if let Some(widget) = section.widget::<S>(order_idx, ext_id) {
                elements.push(widget);
            }
        }
        elements
    }

    fn render_node(&self, ext_id: &str, monitor_ctx: &MonitorCtx) -> Option<ViewNode> {
        let cache_key = (ext_id.to_owned(), monitor_ctx.monitor_name.clone());
        let handle = match crate::luau_renderer::try_extension_handle(&self.extensions, ext_id) {
            Ok(handle) => handle?,
            Err(()) => {
                return self
                    .last_nodes
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get(&cache_key)
                    .cloned()
                    .map(|node| node.with_stale_hint(ext_id, "extension manager busy"));
            }
        };
        let disp = self.dispatcher.clone();
        let outcome = handle.render_bar_with_timeout(monitor_ctx, self.render_wait, move || {
            disp.dispatch(kylver_shell_core::ShellAction::RequestRedraw);
        });
        let node = outcome.into_node();
        let mut last = self
            .last_nodes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &node {
            Some(rendered) => {
                last.insert(cache_key, rendered.clone());
            }
            None => {
                last.remove(&cache_key);
            }
        }
        node
    }
}

struct SectionTarget<'a> {
    ctx: &'a SurfaceContext,
    look: &'a KylverLook,
    edge: BarEdge,
    metrics: BarMetrics,
}

#[derive(Clone)]
struct SectionRender<'a> {
    composer: &'a LuauBarExtensions,
    ctx: &'a SurfaceContext,
    look: &'a KylverLook,
    edge: BarEdge,
    metrics: BarMetrics,
    filter_section: Option<BarSection>,
    action_sink: Arc<dyn LuauActionSink>,
    monitor_name: String,
    output_size: (f32, f32),
    monitor_gid: Option<u32>,
    floating_margins: Option<(f32, f32)>,
    bar_thickness: f32,
    bleed_px: f32,
}

impl SectionRender<'_> {
    fn available_bar_span(&self, ext_id: &str) -> Option<f32> {
        // Only the vertical tray consumes this hint. Keep unrelated widgets' cache
        // keys independent of drawer motion and changes in adjacent zones.
        if !self.edge.is_vertical() || ext_id != "kylver.tray" {
            return None;
        }
        let height = |key: &str| rune::memo::layout_size(key).unwrap_or_default()[1];
        let zone = |suffix: &str| height(&format!("{}-{suffix}", self.composer.bar_key));
        // The middle track already excludes both edges, gaps and margins. Its
        // centering spacer is reclaimable; the clock and both neighbours are not.
        let occupied = zone("zone-center-begin") + zone("zone-center") + zone("zone-center-end");
        let spare = (zone("middle") - occupied).max(0.0);
        let current = height("luau-bar-anchor:kylver.tray");
        Some(current + spare)
    }

    fn monitor_context(&self, ext_id: &str) -> MonitorCtx {
        MonitorCtx {
            monitor_name: self.monitor_name.clone(),
            width: self.output_size.0.round().max(1.0) as u32,
            height: self.output_size.1.round().max(1.0) as u32,
            scale: self.ctx.scale as f64,
            bar_position: bar_edge_name(self.edge).to_owned(),
            bar_thickness: self.bar_thickness,
            available_bar_span: self.available_bar_span(ext_id),
            font_scale: self.look.font_scale(),
            vertical: self.edge.is_vertical(),
            panel_open: self.ctx.is_popout_owner(ext_id),
            fullscreen: false,
            reduce_motion: !self.look.animations,
        }
    }

    fn widget<S: LuauHostTarget>(&self, order_idx: usize, ext_id: String) -> Option<El> {
        let monitor_ctx = self.monitor_context(&ext_id);
        let view_node = self.composer.render_node(&ext_id, &monitor_ctx)?;
        let mut render_ctx = RenderViewCtx::bar(
            self.look,
            self.edge,
            self.metrics,
            ext_id.clone(),
            Arc::clone(&self.action_sink),
        )
        .with_image_pool(Arc::clone(&self.composer.image_pool))
        .with_monitor(Some(self.monitor_name.clone()), self.monitor_gid)
        .with_bar_geometry(
            self.bar_thickness,
            self.floating_margins,
            self.output_size,
            self.bleed_px,
        )
        .with_tooltip_anchors(Arc::clone(&self.composer.tooltip_anchors));
        render_ctx.output_local_layout = self.composer.output_local_layout;

        let rendered = render_view_node_for::<S>(&view_node, &render_ctx);
        Some(self.anchor::<S>(ext_id, order_idx, rendered))
    }

    fn anchor<S: LuauHostTarget>(&self, ext_id: String, order_idx: usize, rendered: El) -> El {
        let Self {
            edge,
            bar_thickness,
            floating_margins,
            output_size,
            bleed_px,
            monitor_gid,
            ..
        } = *self;
        let anchors = Arc::clone(&self.composer.bar_anchors);
        let anchor_mon = self.monitor_name.clone();
        let section = self.filter_section.unwrap_or(BarSection::Right);
        let output_local = self.composer.output_local_layout;

        el().key(format!("luau-bar-anchor:{ext_id}"))
            .on_layout(move |_state: &mut S, rect: [f32; 4]| {
                let local = LogicalRect::from_array(rect);
                let translated = if output_local {
                    local
                } else {
                    translate_bar_rect_to_monitor_with_bleed(
                        local,
                        edge,
                        bar_thickness,
                        floating_margins,
                        output_size,
                        bleed_px,
                    )
                };
                anchors.record(BarWidgetAnchor {
                    owner_id: ext_id.clone(),
                    monitor_name: anchor_mon.clone(),
                    monitor_global_id: monitor_gid,
                    section,
                    order: order_idx,
                    rect: translated,
                    has_panel: true,
                });
            })
            .child(rendered)
    }
}

/// Standalone 5-zone status bar [`ShellComponent`] powered by [`LuauBarExtensions`], falling back
/// cleanly to the built-in Rust [`StatusBar`] whenever no Luau bar extensions are loaded.
pub struct LuauStatusBar {
    panel_id: String,
    composer: LuauBarExtensions,
    fallback: StatusBar,
}

impl std::fmt::Debug for LuauStatusBar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LuauStatusBar")
            .field("panel_id", &self.panel_id)
            .field("has_bar_extensions", &self.composer.has_bar_extensions())
            .finish_non_exhaustive()
    }
}

impl LuauStatusBar {
    /// Creates a new [`LuauStatusBar`] for `output`.
    #[must_use]
    pub fn for_output(output: &OutputInfo, composer: LuauBarExtensions) -> Self {
        Self::new(bar_panel_id(&output.connector_name), composer)
    }

    /// Creates a new [`LuauStatusBar`] with an explicit `panel_id`.
    #[must_use]
    pub fn new(panel_id: impl Into<String>, mut composer: LuauBarExtensions) -> Self {
        let id = panel_id.into();
        composer.bar_key = Arc::from(id.as_str());
        let fallback = StatusBar::new()
            .with_panel_id(id.clone())
            .with_output_local_layout(composer.output_local_layout)
            .with_bar_anchors(Arc::clone(&composer.bar_anchors));
        Self {
            panel_id: id,
            composer,
            fallback,
        }
    }
}

const fn section_to_bar_zone(section: BarSection) -> BarZone {
    match section {
        BarSection::Left => BarZone::Left,
        BarSection::CenterBegin => BarZone::CenterBegin,
        BarSection::Center => BarZone::Center,
        BarSection::CenterEnd => BarZone::CenterEnd,
        BarSection::Right => BarZone::Right,
    }
}

const fn bar_zone_to_section(zone: BarZone) -> BarSection {
    match zone {
        BarZone::Left => BarSection::Left,
        BarZone::CenterBegin => BarSection::CenterBegin,
        BarZone::Center => BarSection::Center,
        BarZone::CenterEnd => BarSection::CenterEnd,
        BarZone::Right => BarSection::Right,
    }
}

fn resolve_extension_section(defaults: &serde_json::Map<String, serde_json::Value>) -> BarSection {
    match defaults
        .get("section")
        .and_then(serde_json::Value::as_str)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("left") => BarSection::Left,
        Some("center-begin" | "center_begin") => BarSection::CenterBegin,
        Some("center") => BarSection::Center,
        Some("center-end" | "center_end") => BarSection::CenterEnd,
        _ => BarSection::Right,
    }
}

const fn bar_edge_name(edge: BarEdge) -> &'static str {
    match edge {
        BarEdge::Top => "top",
        BarEdge::Bottom => "bottom",
        BarEdge::Left => "left",
        BarEdge::Right => "right",
    }
}

#[cfg(test)]
mod tests;
