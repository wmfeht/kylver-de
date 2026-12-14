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

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use kylver_kit::look::KylverLook;
use kylver_luau::{ExtensionKind, ExtensionManager, ExtensionStatus, ManifestSource, MonitorCtx};
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::{BarLayoutConfig, BarZone, ServiceSlice};
use kylver_shell_core::{
    BarAnchorRegistry, BarEdge, BarSection, BarWidgetAnchor, ComponentHost, DEFAULT_OUTPUT_HEIGHT,
    DEFAULT_OUTPUT_WIDTH, LogicalRect, OutputInfo, ShellComponent, ShellDispatcher, SurfaceContext,
    SurfacePlacement, SurfaceSpec, bar_chrome_local_rect, compute_bar_bleed_insets,
    expand_bar_rect_with_bleed, translate_bar_rect_to_monitor_with_bleed,
};
use rune::{Cx, El, el};

use crate::bar::chrome::{
    BarMetrics, FiveZoneBarOptions, FiveZoneSlots, bar_glass_spec, compose_five_zone_bar,
};
use crate::bar::status_bar::{
    BAR_HEIGHT, RightIndicatorsHook, StatusBar, StatusBarState, ZoneIndicatorsHook, bar_panel_id,
};
use crate::luau_renderer::{
    ExtensionActionSink, LuauActionSink, LuauHostTarget, RenderViewCtx, ScaledImagePool,
    TooltipAnchorCache, default_image_cache, render_view_node_for,
};

/// Slices subscribed to by [`LuauStatusBar`] so bar extensions refresh on any relevant state update.
pub const LUAU_BAR_SLICES: &[ServiceSlice] = &ServiceSlice::ALL;

/// Composes active [`ExtensionKind::Bar`] Luau extensions into either [`crate::bar::StatusBar`]
/// via [`Self::right_indicators_hook`] or a standalone [`LuauStatusBar`].
#[derive(Clone)]
pub struct LuauBarExtensions {
    extensions: Arc<Mutex<ExtensionManager>>,
    bar_anchors: Arc<BarAnchorRegistry>,
    tooltip_anchors: Arc<TooltipAnchorCache>,
    image_pool: Arc<ScaledImagePool>,
    dispatcher: ShellDispatcher,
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
        Self {
            extensions,
            bar_anchors,
            tooltip_anchors: Arc::new(TooltipAnchorCache::default()),
            image_pool: default_image_cache(),
            dispatcher,
        }
    }

    /// Returns `true` if at least one active [`ExtensionKind::Bar`] extension is currently loaded.
    #[must_use]
    pub fn has_bar_extensions(&self) -> bool {
        let mgr = self
            .extensions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        mgr.list_extensions().into_iter().any(|ext| {
            ext.status == ExtensionStatus::Active && ext.manifest.has_kind(ExtensionKind::Bar)
        })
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
        let mgr = self
            .extensions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let active_bar_exts: Vec<_> = mgr
            .list_extensions()
            .into_iter()
            .filter(|ext| {
                ext.status == ExtensionStatus::Active && ext.manifest.has_kind(ExtensionKind::Bar)
            })
            .collect();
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
            .filter(|ext| default_layout.contains(&ext.id).is_none())
            .filter(|ext| !(ext.source == ManifestSource::Bundled && ext.id.starts_with("kylver.")))
            .filter(|ext| resolve_extension_section(&ext.manifest.defaults) == section)
            .map(|ext| {
                let prio = ext
                    .manifest
                    .defaults
                    .get("priority")
                    .and_then(serde_json::Value::as_i64)
                    .unwrap_or(0);
                (prio, ext.id)
            })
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

    /// Builds a [`RightIndicatorsHook`] that renders active `right`-section Luau bar extensions
    /// inside [`crate::bar::StatusBar`]'s right zone (falling back to an empty `Vec` when no
    /// right-section extensions are loaded).
    #[must_use]
    pub fn right_indicators_hook(&self) -> RightIndicatorsHook {
        self.right_indicators_hook_for::<StatusBarState>()
    }

    /// Builds a [`RightIndicatorsHook`] targeting an arbitrary [`LuauHostTarget`] runtime state `S`
    /// (for example [`ComponentHost`] when hosting [`crate::bar::StatusBar`] via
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
                composer.render_section_for::<StatusBarState>(
                    ctx,
                    look,
                    edge,
                    metrics,
                    Some(section),
                )
            },
        )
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

        let mut elements = Vec::with_capacity(ext_ids.len());
        for (order_idx, ext_id) in ext_ids.into_iter().enumerate() {
            let monitor_ctx = MonitorCtx {
                monitor_name: monitor_name.clone(),
                width: output_size.0.round().max(1.0) as u32,
                height: output_size.1.round().max(1.0) as u32,
                scale: ctx.scale as f64,
                bar_position: bar_edge_name(edge).to_owned(),
                bar_thickness,
                font_scale: 1.0,
                vertical: edge.is_vertical(),
                panel_open: ctx.is_popout_owner(&ext_id),
                fullscreen: false,
                reduce_motion: !look.animations,
            };

            let maybe_node = {
                let mut mgr = self
                    .extensions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    mgr.render_bar(&ext_id, &monitor_ctx)
                })) {
                    Ok(node) => node,
                    Err(_) => {
                        tracing::error!(
                            extension = %ext_id,
                            "isolated panic inside Luau extension render_bar; skipping widget"
                        );
                        None
                    }
                }
            };

            let Some(view_node) = maybe_node else {
                continue;
            };

            let render_ctx = RenderViewCtx::bar(
                look,
                edge,
                metrics,
                ext_id.clone(),
                Arc::clone(&action_sink),
            )
            .with_image_pool(Arc::clone(&self.image_pool))
            .with_monitor(Some(monitor_name.clone()), monitor_gid)
            .with_bar_geometry(bar_thickness, floating_margins, output_size, bleed_px)
            .with_tooltip_anchors(Arc::clone(&self.tooltip_anchors));

            let rendered = render_view_node_for::<S>(&view_node, &render_ctx);
            let anchors = Arc::clone(&self.bar_anchors);
            let anchor_ext_id = ext_id.clone();
            let anchor_mon = monitor_name.clone();
            let section = filter_section.unwrap_or(BarSection::Right);

            let wrapped = el()
                .key(format!("luau-bar-anchor:{ext_id}"))
                .on_layout(move |_state: &mut S, rect: [f32; 4]| {
                    let translated = translate_bar_rect_to_monitor_with_bleed(
                        LogicalRect::from_array(rect),
                        edge,
                        bar_thickness,
                        floating_margins,
                        output_size,
                        bleed_px,
                    );
                    anchors.record(BarWidgetAnchor {
                        owner_id: anchor_ext_id.clone(),
                        monitor_name: anchor_mon.clone(),
                        monitor_global_id: monitor_gid,
                        section,
                        order: order_idx,
                        rect: translated,
                        has_panel: true,
                    });
                })
                .child(rendered);
            elements.push(wrapped);
        }
        elements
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
        let panel_id = bar_panel_id(&output.connector_name);
        let fallback =
            StatusBar::for_output(output).with_bar_anchors(Arc::clone(&composer.bar_anchors));
        Self {
            panel_id,
            composer,
            fallback,
        }
    }

    /// Creates a new [`LuauStatusBar`] with an explicit `panel_id`.
    #[must_use]
    pub fn new(panel_id: impl Into<String>, composer: LuauBarExtensions) -> Self {
        let id = panel_id.into();
        let fallback = StatusBar::new()
            .with_panel_id(id.clone())
            .with_bar_anchors(Arc::clone(&composer.bar_anchors));
        Self {
            panel_id: id,
            composer,
            fallback,
        }
    }
}

impl ShellComponent for LuauStatusBar {
    fn spec(&self) -> SurfaceSpec {
        SurfaceSpec::bar(self.panel_id.clone(), BarEdge::Top, BAR_HEIGHT)
    }

    fn interested_slices(&self) -> &'static [ServiceSlice] {
        LUAU_BAR_SLICES
    }

    fn glass_spec(&self, ctx: &SurfaceContext) -> PanelGlassSpec {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        bar_glass_spec(ctx.snapshot.config.bar.background, &look)
    }

    fn font_families(&self, ctx: &SurfaceContext) -> Option<(String, String)> {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        Some(crate::shell_font_families_for_look(&look, None))
    }

    fn view(&self, ctx: &SurfaceContext, cx: &mut Cx<ComponentHost>) -> El {
        if !self.composer.has_bar_extensions() {
            return self.fallback.view(ctx, cx);
        }

        let look = crate::look_from_snapshot(&ctx.snapshot);
        let bar_cfg = &ctx.snapshot.config.bar;
        let edge = bar_cfg.position;
        let metrics = BarMetrics::from_look(&look).with_height_scale(bar_cfg.bar_height_scale);
        let zones = FiveZoneSlots {
            left: self.composer.render_section_for::<ComponentHost>(
                ctx,
                &look,
                edge,
                metrics,
                Some(BarSection::Left),
            ),
            center_begin: self.composer.render_section_for::<ComponentHost>(
                ctx,
                &look,
                edge,
                metrics,
                Some(BarSection::CenterBegin),
            ),
            center: self.composer.render_section_for::<ComponentHost>(
                ctx,
                &look,
                edge,
                metrics,
                Some(BarSection::Center),
            ),
            center_end: self.composer.render_section_for::<ComponentHost>(
                ctx,
                &look,
                edge,
                metrics,
                Some(BarSection::CenterEnd),
            ),
            right: self.composer.render_section_for::<ComponentHost>(
                ctx,
                &look,
                edge,
                metrics,
                Some(BarSection::Right),
            ),
        };

        let bar_fx = look.effects.for_bar();
        let shadow_bleed = look.bar_shadow_bleed_px(
            bar_cfg.floating,
            bar_cfg.background == crate::BarBackgroundMode::Transparent,
        );
        let output_size = ctx.output_size();
        let bleed_insets = compute_bar_bleed_insets(
            edge,
            (
                output_size.0.max(DEFAULT_OUTPUT_WIDTH.min(output_size.0)),
                output_size.1.max(DEFAULT_OUTPUT_HEIGHT.min(output_size.1)),
            ),
            bar_cfg
                .floating
                .then_some((bar_cfg.floating_margin_x, bar_cfg.floating_margin_y)),
            shadow_bleed,
        );

        compose_five_zone_bar(
            FiveZoneBarOptions {
                key: &self.panel_id,
                edge,
                metrics,
                background: bar_cfg.background,
                floating: bar_cfg.floating,
                effects: Some(bar_fx),
                shadow_bleed: bleed_insets.inward,
                shadow_bleed_outer: bleed_insets.outer,
                shadow_bleed_side: bleed_insets.side,
                show_border: bar_fx.bar_border,
                ..FiveZoneBarOptions::default()
            },
            zones,
            &look,
        )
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
        let bar_cfg = &ctx.snapshot.config.bar;
        let bleed_px = look.bar_shadow_bleed_px(
            bar_cfg.floating,
            bar_cfg.background == crate::BarBackgroundMode::Transparent,
        );
        if bleed_px <= 0.0 {
            return None;
        }
        if !ctx.visible {
            return Some(Vec::new());
        }
        let target_key = if self.composer.has_bar_extensions() {
            self.panel_id.as_str()
        } else {
            "status-bar-root"
        };
        if let Some(bar_rect) = elements
            .iter()
            .find(|el| !el.exiting && el.key.as_deref() == Some(target_key))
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
        let edge = bar_cfg.position;
        let metrics = BarMetrics::from_look(&look).with_height_scale(bar_cfg.bar_height_scale);
        let thickness = metrics.bar_thickness(edge);
        let output_size = ctx.output_size();
        let base_rect = SurfacePlacement::Bar {
            edge,
            thickness: thickness.max(1.0),
            floating_margin_x: bar_cfg.floating_margin_x,
            floating_margin_y: bar_cfg.floating_margin_y,
        }
        .resolve_rect(output_size, bar_cfg.floating);
        let insets = compute_bar_bleed_insets(
            edge,
            output_size,
            bar_cfg
                .floating
                .then_some((bar_cfg.floating_margin_x, bar_cfg.floating_margin_y)),
            bleed_px,
        );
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
        if !self.composer.has_bar_extensions() {
            return self.fallback.desired_geometry(ctx, output_size, floating);
        }
        let look = crate::look_from_snapshot(&ctx.snapshot);
        let bar_cfg = &ctx.snapshot.config.bar;
        let edge = bar_cfg.position;
        let metrics = BarMetrics::from_look(&look).with_height_scale(bar_cfg.bar_height_scale);
        let thickness = metrics.bar_thickness(edge);
        let fx = bar_cfg.floating_margin_x;
        let fy = bar_cfg.floating_margin_y;
        let base_rect = SurfacePlacement::Bar {
            edge,
            thickness: thickness.max(1.0),
            floating_margin_x: fx,
            floating_margin_y: fy,
        }
        .resolve_rect(output_size, floating);
        let bleed_px = look.bar_shadow_bleed_px(
            floating,
            bar_cfg.background == crate::BarBackgroundMode::Transparent,
        );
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
        if !self.composer.has_bar_extensions() {
            return self.fallback.desired_exclusive_zone(ctx, visible, floating);
        }
        if !visible || floating {
            return Some(None);
        }
        let look = crate::look_from_snapshot(&ctx.snapshot);
        let bar_cfg = &ctx.snapshot.config.bar;
        let edge = bar_cfg.position;
        let metrics = BarMetrics::from_look(&look).with_height_scale(bar_cfg.bar_height_scale);
        let thickness = metrics.bar_thickness(edge);
        let zone_px = if thickness.is_finite() && thickness > 0.0 {
            thickness.ceil() as u32
        } else {
            30
        };
        Some(Some((edge, zone_px)))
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
mod tests {
    use kylver_luau::NoopHostBridge;
    use kylver_services::ServiceHub;
    use kylver_shell_core::{ComponentPanelDriver, PanelDriver};
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn luau_bar_extensions_returns_empty_hook_and_falls_back_when_no_extensions_loaded() {
        let mgr = Arc::new(Mutex::new(ExtensionManager::new(Arc::new(NoopHostBridge))));
        let anchors = Arc::new(BarAnchorRegistry::new());
        let composer = LuauBarExtensions::new(mgr, anchors, ShellDispatcher::noop());
        assert!(!composer.has_bar_extensions());

        let hub = ServiceHub::offline();
        let snap = Arc::new(hub.snapshot());
        let ctx = SurfaceContext::new("bar:DP-1", snap, None, (1280.0, 30.0), 1.0, true);
        let look = KylverLook::default();
        let hook = composer.right_indicators_hook();
        assert!(hook(&ctx, &look, BarEdge::Top, BarMetrics::from_look(&look)).is_empty());

        let bar = LuauStatusBar::new("bar:DP-1", composer);
        let mut driver = ComponentPanelDriver::new(Box::new(bar), ctx, ShellDispatcher::noop())
            .expect("create luau status bar driver");
        let meta = driver
            .step_frame(0.0, &ShellDispatcher::noop())
            .expect("step fallback bar")
            .expect("initial commit");
        assert!(meta.instance_count > 0);
    }

    #[test]
    fn luau_bar_extensions_renders_loaded_bar_extension_and_captures_anchor() {
        let tmp = TempDir::new().expect("tempdir");
        let ext_dir = tmp.path().join("hello-bar");
        std::fs::create_dir_all(&ext_dir).expect("mkdir");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            r#"
id = "test.hello"
name = "Hello"
version = "0.1.0"
kinds = ["bar"]
[defaults]
section = "right"
"#,
        )
        .expect("write manifest");
        std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local ext = {}
function ext.render_bar(_state, _ctx)
    return ui.text("Hello Bar")
end
return ext
"#,
        )
        .expect("write script");

        let mut mgr = ExtensionManager::with_dirs(
            Arc::new(NoopHostBridge),
            Some(tmp.path().to_path_buf()),
            None,
        );
        let errs = mgr.discover_and_load();
        assert!(errs.is_empty(), "unexpected load errors: {errs:?}");

        let mgr = Arc::new(Mutex::new(mgr));
        let anchors = Arc::new(BarAnchorRegistry::new());
        let composer = LuauBarExtensions::new(mgr, Arc::clone(&anchors), ShellDispatcher::noop());
        assert!(composer.has_bar_extensions());

        let hub = ServiceHub::offline();
        let snap = Arc::new(hub.snapshot());
        let ctx = SurfaceContext::new("bar:DP-1", snap, None, (1280.0, 30.0), 1.0, true);
        let bar = LuauStatusBar::new("bar:DP-1", composer);
        let mut driver = ComponentPanelDriver::new(Box::new(bar), ctx, ShellDispatcher::noop())
            .expect("create driver");
        let meta = driver
            .step_frame(0.0, &ShellDispatcher::noop())
            .expect("step frame")
            .expect("commit");
        assert!(meta.instance_count > 0);
        // Second step delivers Rune `on_layout` callbacks after initial layout pass.
        let _ = driver
            .step_frame(1.0 / 60.0, &ShellDispatcher::noop())
            .expect("second step for on_layout");
        assert!(
            anchors.any_for_owner("test.hello").is_some(),
            "bar extension must record anchor rect into BarAnchorRegistry"
        );
    }

    #[test]
    fn right_indicators_hook_excludes_left_and_center_bar_extensions() {
        let tmp = TempDir::new().expect("tempdir");
        for (id, section) in [
            ("test.left", "left"),
            ("test.center", "center"),
            ("test.right", "right"),
        ] {
            let ext_dir = tmp.path().join(id);
            std::fs::create_dir_all(&ext_dir).expect("mkdir");
            std::fs::write(
                ext_dir.join("manifest.toml"),
                format!(
                    r#"
id = "{id}"
name = "{id}"
version = "0.1.0"
kinds = ["bar"]
[defaults]
section = "{section}"
"#
                ),
            )
            .expect("write manifest");
            std::fs::write(
                ext_dir.join("init.luau"),
                r#"
local ext = {}
function ext.render_bar(_state, _ctx)
    return ui.text("widget")
end
return ext
"#,
            )
            .expect("write script");
        }

        let mut mgr = ExtensionManager::with_dirs(
            Arc::new(NoopHostBridge),
            Some(tmp.path().to_path_buf()),
            None,
        );
        assert!(mgr.discover_and_load().is_empty());

        let mgr = Arc::new(Mutex::new(mgr));
        let anchors = Arc::new(BarAnchorRegistry::new());
        let composer = LuauBarExtensions::new(mgr, anchors, ShellDispatcher::noop());

        let hub = ServiceHub::offline();
        let snap = Arc::new(hub.snapshot());
        let ctx = SurfaceContext::new("bar:DP-1", snap, None, (1280.0, 30.0), 1.0, true);
        let look = KylverLook::default();
        let hook = composer.right_indicators_hook();
        let rendered = hook(&ctx, &look, BarEdge::Top, BarMetrics::from_look(&look));
        assert_eq!(
            rendered.len(),
            1,
            "right_indicators_hook must only render right-section extensions"
        );
    }

    #[test]
    fn bar_layout_config_orders_and_filters_zones_and_falls_back_to_manifest_defaults() {
        let tmp = TempDir::new().expect("tempdir");
        for (id, section, priority) in [
            ("test.alpha", "right", 20),
            ("test.beta", "right", 10),
            ("test.gamma", "left", 5),
        ] {
            let ext_dir = tmp.path().join(id);
            std::fs::create_dir_all(&ext_dir).expect("mkdir");
            std::fs::write(
                ext_dir.join("manifest.toml"),
                format!(
                    r#"
id = "{id}"
name = "{id}"
version = "0.1.0"
kinds = ["bar"]
[defaults]
section = "{section}"
priority = {priority}
"#
                ),
            )
            .expect("write manifest");
            std::fs::write(
                ext_dir.join("init.luau"),
                r#"
local ext = {}
function ext.render_bar(_state, _ctx)
    return ui.text("ok")
end
return ext
"#,
            )
            .expect("write script");
        }

        let mut mgr = ExtensionManager::with_dirs(
            Arc::new(NoopHostBridge),
            Some(tmp.path().to_path_buf()),
            None,
        );
        assert!(mgr.discover_and_load().is_empty());

        let mgr = Arc::new(Mutex::new(mgr));
        let anchors = Arc::new(BarAnchorRegistry::new());
        let composer = LuauBarExtensions::new(mgr, anchors, ShellDispatcher::noop());

        // When bar.layout is None, fallback uses manifest section + priority ordering.
        assert_eq!(
            composer.extension_ids_for_section_with_layout(BarSection::Right, None),
            vec!["test.beta".to_owned(), "test.alpha".to_owned()]
        );
        assert_eq!(
            composer.extension_ids_for_section_with_layout(BarSection::Left, None),
            vec!["test.gamma".to_owned()]
        );

        // When bar.layout is Some(...), exact configured zone membership and ordering wins,
        // unlisted widgets are omitted, and unknown widget IDs are safely ignored.
        let layout = BarLayoutConfig {
            left: vec!["test.alpha".to_owned(), "test.missing".to_owned()],
            center_begin: Vec::new(),
            center: vec!["test.gamma".to_owned()],
            center_end: Vec::new(),
            right: vec!["test.beta".to_owned()],
        };
        assert_eq!(
            composer.extension_ids_for_section_with_layout(BarSection::Left, Some(&layout)),
            vec!["test.alpha".to_owned()]
        );
        assert_eq!(
            composer.extension_ids_for_section_with_layout(BarSection::Center, Some(&layout)),
            vec!["test.gamma".to_owned()]
        );
        assert_eq!(
            composer.extension_ids_for_section_with_layout(BarSection::Right, Some(&layout)),
            vec!["test.beta".to_owned()]
        );
        assert!(
            composer
                .extension_ids_for_section_with_layout(BarSection::CenterEnd, Some(&layout))
                .is_empty()
        );
    }

    #[test]
    fn status_bar_renders_luau_widgets_across_all_five_zones_via_bar_layout() {
        use kylver_shell_core::OutputInfo;

        use crate::bar::status_bar::{StatusBar, bar_panel_id, embedded_shell_fonts};

        let tmp = TempDir::new().expect("tempdir");
        let widgets = [
            ("test.w_left", "L", BarSection::Left),
            ("test.w_cbegin", "CB", BarSection::CenterBegin),
            ("test.w_center", "C", BarSection::Center),
            ("test.w_cend", "CE", BarSection::CenterEnd),
            ("test.w_right", "R", BarSection::Right),
        ];

        // Deliberately declare manifest `section = "right"` for all 5 widgets so placing 4 of
        // them in non-right zones via `bar.layout` verifies they still render in live `StatusBar`.
        for (id, label, _) in widgets {
            let ext_dir = tmp.path().join(id);
            std::fs::create_dir_all(&ext_dir).expect("mkdir");
            std::fs::write(
                ext_dir.join("manifest.toml"),
                format!(
                    r#"
id = "{id}"
name = "{id}"
version = "0.1.0"
kinds = ["bar"]
[defaults]
section = "right"
"#
                ),
            )
            .expect("write manifest");
            std::fs::write(
                ext_dir.join("init.luau"),
                format!(
                    r#"
local ext = {{}}
function ext.render_bar(_state, _ctx)
    return ui.text("{label}")
end
return ext
"#
                ),
            )
            .expect("write script");
        }

        let mut mgr = ExtensionManager::with_dirs(
            Arc::new(NoopHostBridge),
            Some(tmp.path().to_path_buf()),
            None,
        );
        let errs = mgr.discover_and_load();
        assert!(errs.is_empty(), "unexpected load errors: {errs:?}");

        let mgr = Arc::new(Mutex::new(mgr));
        let anchors = Arc::new(BarAnchorRegistry::new());
        let composer = LuauBarExtensions::new(mgr, Arc::clone(&anchors), ShellDispatcher::noop());

        let hub = ServiceHub::offline();
        let mut snap = hub.snapshot();
        snap.config.bar.layout = Some(BarLayoutConfig {
            left: vec!["test.w_left".to_owned()],
            center_begin: vec!["test.w_cbegin".to_owned()],
            center: vec!["test.w_center".to_owned()],
            center_end: vec!["test.w_cend".to_owned()],
            right: vec!["test.w_right".to_owned()],
        });

        let output = OutputInfo::new(1, "DP-1", 1440.0, 900.0, 1.0, 60_000);
        let ctx = SurfaceContext::new(
            bar_panel_id(&output.connector_name),
            Arc::new(snap),
            Some(output.clone()),
            (1440.0, 30.0),
            1.0,
            true,
        );

        let mut driver = StatusBar::for_output(&output)
            .with_zone_indicators(composer.zone_indicators_hook())
            .with_shell_fonts(embedded_shell_fonts())
            .into_driver(ctx)
            .expect("create status bar driver with 5-zone indicators");

        let _ = driver
            .step_frame(0.0, &ShellDispatcher::noop())
            .expect("initial status bar frame");
        let _ = driver
            .step_frame(1.0 / 60.0, &ShellDispatcher::noop())
            .expect("second frame delivers on_layout");

        let mut xs = Vec::new();
        for (id, _, expected_section) in widgets {
            let anchor = anchors
                .any_for_owner(id)
                .unwrap_or_else(|| panic!("expected rendered anchor for widget `{id}`"));
            assert_eq!(
                anchor.section, expected_section,
                "widget `{id}` must record configured section"
            );
            assert!(
                anchor.rect.width > 0.0,
                "widget `{id}` must have non-zero rendered width"
            );
            xs.push(anchor.rect.x);
        }
        assert!(
            xs.windows(2).all(|w| w[0] < w[1]),
            "5-zone widgets must lay out left-to-right across zones: {xs:?}"
        );
    }

    #[test]
    fn default_bar_config_with_all_bundled_extensions_matches_default_bundled_layout() {
        let bundled_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("extensions");

        let mut mgr =
            ExtensionManager::with_dirs(Arc::new(NoopHostBridge), Some(bundled_dir.clone()), None);
        let errs = mgr.discover_and_load();
        assert!(
            errs.is_empty(),
            "all 22 bundled extensions must load: {errs:?}"
        );
        assert_eq!(
            mgr.list_extensions().len(),
            22,
            "expected all 22 bundled extensions to be loaded"
        );

        let default_cfg = kylver_services::BarConfig::default();
        assert!(default_cfg.layout.is_none());
        let expected = BarLayoutConfig::default_bundled();

        let mgr = Arc::new(Mutex::new(mgr));
        let anchors = Arc::new(BarAnchorRegistry::new());
        let composer = LuauBarExtensions::new(mgr, anchors, ShellDispatcher::noop());

        for zone in BarZone::ALL {
            let section = bar_zone_to_section(zone);
            assert_eq!(
                composer
                    .extension_ids_for_section_with_layout(section, default_cfg.layout.as_ref()),
                expected.zone(zone),
                "zone {zone:?} mismatch with BarConfig::default() (layout = None)"
            );
        }

        let all_ids = composer.all_bar_extension_ids_with_layout(default_cfg.layout.as_ref());
        assert_eq!(all_ids.len(), 11);
        assert_eq!(
            composer
                .extension_ids_for_section_with_layout(BarSection::Right, None)
                .first()
                .map(String::as_str),
            Some("kylver.tray"),
            "kylver.tray must be first in Right zone by default"
        );
        for opt_in in [
            "kylver.perf",
            "kylver.monitor",
            "kylver.capture",
            "kylver.clipboard",
            "kylver.emojis",
            "kylver.theme-picker",
            "kylver.wallpaper-picker",
        ] {
            assert!(
                !all_ids.iter().any(|id| id == opt_in),
                "opt-in bundled extension `{opt_in}` must be excluded by default when bar.layout is None"
            );
        }

        // A user-installed custom bar extension is preserved cleanly alongside default_bundled().
        let user_tmp = TempDir::new().expect("user tempdir");
        let custom_dir = user_tmp.path().join("acme.weather");
        std::fs::create_dir_all(&custom_dir).expect("mkdir custom");
        std::fs::write(
            custom_dir.join("manifest.toml"),
            r#"
id = "acme.weather"
name = "Weather"
version = "0.1.0"
kinds = ["bar"]
[defaults]
section = "center-end"
priority = 10
"#,
        )
        .expect("write custom manifest");
        std::fs::write(
            custom_dir.join("init.luau"),
            r#"
local M = {}
function M.render_bar() return ui.text("22C") end
return M
"#,
        )
        .expect("write custom script");

        let mut mgr_with_user = ExtensionManager::with_dirs(
            Arc::new(NoopHostBridge),
            Some(bundled_dir),
            Some(user_tmp.path().to_path_buf()),
        );
        let user_errs = mgr_with_user.discover_and_load();
        assert!(
            user_errs.is_empty(),
            "load errors with user ext: {user_errs:?}"
        );
        let composer_with_user = LuauBarExtensions::new(
            Arc::new(Mutex::new(mgr_with_user)),
            Arc::new(BarAnchorRegistry::new()),
            ShellDispatcher::noop(),
        );
        assert_eq!(
            composer_with_user.extension_ids_for_section_with_layout(BarSection::CenterEnd, None),
            vec!["kylver.indicators".to_owned(), "acme.weather".to_owned()],
            "user custom bar extensions must be preserved alongside default_bundled()"
        );
    }

    #[test]
    fn luau_status_bar_dynamically_inherits_bar_glass_spec_and_font_families() {
        let mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
            Arc::new(NoopHostBridge),
            None,
            None,
        )));
        let composer = LuauBarExtensions::new(
            mgr,
            Arc::new(BarAnchorRegistry::new()),
            ShellDispatcher::noop(),
        );
        let bar = LuauStatusBar::new("bar:DP-1", composer);

        let hub = ServiceHub::offline();
        let mut trans_snap = hub.snapshot();
        trans_snap.config.bar.background = crate::BarBackgroundMode::Transparent;
        trans_snap.theme.tokens.typography.sans = "IBM Plex Sans".to_owned();
        trans_snap.theme.tokens.typography.mono = "Fira Code".to_owned();
        trans_snap.theme.revision = 1;
        let trans_ctx = SurfaceContext::new(
            "bar:DP-1",
            Arc::new(trans_snap.clone()),
            None,
            (1440.0, BAR_HEIGHT),
            1.0,
            true,
        );
        let mut driver =
            ComponentPanelDriver::new(Box::new(bar), trans_ctx, ShellDispatcher::noop())
                .expect("mount LuauStatusBar");
        assert_eq!(
            driver.glass_spec(),
            PanelGlassSpec {
                blur_px: 0,
                opacity_u8: u8::MAX,
            }
        );

        let mut glassy_snap = trans_snap;
        glassy_snap.config.bar.background = crate::BarBackgroundMode::Glassy;
        glassy_snap.theme.tokens.transparency.surface_opacity = 0.72;
        glassy_snap.theme.tokens.transparency.backdrop_blur = 14.0;
        glassy_snap.theme.tokens.typography.sans = "Ubuntu".to_owned();
        glassy_snap.theme.revision = 2;
        let glassy_ctx = SurfaceContext::new(
            "bar:DP-1",
            Arc::new(glassy_snap),
            None,
            (1440.0, BAR_HEIGHT),
            1.0,
            true,
        );
        driver.on_context(&glassy_ctx);
        let meta = driver
            .step_frame(0.0, &ShellDispatcher::noop())
            .expect("step LuauStatusBar glassy")
            .expect("commit LuauStatusBar glassy");
        assert_eq!(meta.glass.blur_px, 14);
        assert!(meta.glass.opacity_u8 > 0 && meta.glass.opacity_u8 < u8::MAX);
        let (sans, _) = driver
            .cpu_runtime()
            .runtime()
            .state
            .component
            .font_families(&glassy_ctx)
            .expect("LuauStatusBar font_families");
        assert!(sans.contains("Ubuntu"));
    }
}
