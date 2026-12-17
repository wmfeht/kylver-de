// SPDX-License-Identifier: MIT

//! Shell component adapter and conversion to the stateful Rune driver.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use kylver_kit::fonts::{
    ShellFonts, apply_shell_fonts_to_runtime, register_shell_fonts_on_runtime,
};
use kylver_kit::look::KylverLook;
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::ServiceSlice;
use kylver_shell_core::{
    BarAnchorRegistry, BarEdge, ComponentHost, KeyboardMode, LogicalRect, NotchSpec, OutputInfo,
    PanelDriver, PanelRole, PanelRuntimeError, RunePanelComponent, ShellComponent, ShellDispatcher,
    SurfaceContext, SurfaceLayer, SurfaceSpec,
};
use rune::{Cx, El};

use super::anchors::LocalRects;
use super::commands::CommandTarget;
use super::layout::{self, BarLayout};
use super::render::render_status_bar;
use super::{
    DEFAULT_MIN_WORKSPACES, RenderBarParams, RightIndicatorsHook, STATUS_BAR_ID, STATUS_BAR_SLICES,
    StatusBarState, ZoneIndicatorsHook, bar_panel_id, status_bar_view,
};
use crate::bar::chrome::{BarBackgroundMode, BarMetrics, bar_glass_spec};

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
    local_rects: LocalRects,
    output_local_layout: bool,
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
            output_local_layout: false,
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

    /// Set when embedding the component in a full-output Rune tree, where
    /// control bounds already include the bar's origin.
    #[must_use]
    pub const fn with_output_local_layout(mut self, output_local: bool) -> Self {
        self.output_local_layout = output_local;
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
        let layout = BarLayout::new(self.edge, self.metrics, self.notch.as_ref(), (10.0, 6.0));
        self.surface_spec(layout, bar_glass_spec(self.background, look))
    }

    fn surface_spec(&self, layout: BarLayout, glass: PanelGlassSpec) -> SurfaceSpec {
        let mut spec = SurfaceSpec::bar(self.panel_id.clone(), layout.edge, layout.thickness);
        spec.role = PanelRole::Bar;
        spec.layer = SurfaceLayer::Bar;
        spec.keyboard_mode = KeyboardMode::None;
        spec.initially_visible = self.visible;
        spec.glass_blur_px = glass.blur_px;
        spec.glass_opacity_u8 = glass.opacity_u8;
        spec.placement = layout.placement();
        spec
    }

    fn effective_edge(&self, ctx: &SurfaceContext) -> BarEdge {
        if self.edge_overridden {
            self.edge
        } else {
            ctx.snapshot.config.bar.position
        }
    }

    fn effective_background(&self, ctx: &SurfaceContext) -> BarBackgroundMode {
        if self.background_overridden {
            self.background
        } else {
            ctx.snapshot.config.bar.background
        }
    }

    fn layout(&self, ctx: &SurfaceContext, look: &KylverLook) -> BarLayout {
        let config = &ctx.snapshot.config.bar;
        let metrics = if self.metrics_overridden {
            self.metrics
        } else {
            BarMetrics::from_look(look).with_height_scale(config.bar_height_scale)
        };
        BarLayout::configured(
            self.effective_edge(ctx),
            metrics,
            self.notch.as_ref(),
            config,
        )
    }

    fn shadow_bleed(&self, ctx: &SurfaceContext, look: &KylverLook, floating: bool) -> f32 {
        look.bar_shadow_bleed_px(
            floating,
            self.effective_background(ctx) == BarBackgroundMode::Transparent,
        )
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
        let layout = self.layout(&initial_ctx, &look);
        let glass = bar_glass_spec(self.effective_background(&initial_ctx), &look);
        let spec = self.surface_spec(layout, glass);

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

        let mut component = mount(spec, state)?;
        let valid_dimension = |size: f32| size.is_finite() && size >= 1.0;
        if valid_dimension(logical_size.0) && valid_dimension(logical_size.1) {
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

fn mount(
    spec: SurfaceSpec,
    state: StatusBarState,
) -> Result<RunePanelComponent<StatusBarState>, PanelRuntimeError> {
    Ok(RunePanelComponent::new(spec, state, status_bar_view)?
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
        .with_on_show(|s| s.set_visible(true))
        .with_on_hide(|s| s.set_visible(false))
        .with_on_command(|s, action, args, disp| s.handle_command(action, args, disp))
        .with_on_action_drain(|s, disp| s.drain_actions(disp)))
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
        bar_glass_spec(self.effective_background(ctx), &look)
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
        let edge = self.effective_edge(ctx);
        let background = self.effective_background(ctx);
        let metrics = if self.metrics_overridden {
            self.metrics
        } else {
            super::view_metrics(ctx, &look)
        };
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
            output_local_layout: self.output_local_layout,
        }
        .with_cutout(ctx);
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
        let bleed_px = self.shadow_bleed(ctx, &look, floating);
        layout::input_region(elements, ctx.visible, bleed_px, || {
            self.layout(ctx, &look)
                .surface(ctx.output_size(), floating, bleed_px)
                .chrome_rect()
        })
    }

    fn desired_geometry(
        &self,
        ctx: &SurfaceContext,
        output_size: (f32, f32),
        floating: bool,
    ) -> Option<LogicalRect> {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        let layout = self.layout(ctx, &look);
        let bleed_px = self.shadow_bleed(ctx, &look, floating);
        Some(layout.surface(output_size, floating, bleed_px).geometry())
    }

    fn desired_exclusive_zone(
        &self,
        ctx: &SurfaceContext,
        visible: bool,
        floating: bool,
    ) -> Option<Option<(BarEdge, u32)>> {
        if !visible {
            return Some(None);
        }
        let look = crate::look_from_snapshot(&ctx.snapshot);
        Some(Some(self.layout(ctx, &look).exclusive_zone(floating)))
    }

    fn on_command(
        &mut self,
        action: &str,
        _args: &[String],
        dispatcher: &ShellDispatcher,
    ) -> Result<serde_json::Value, String> {
        CommandTarget {
            panel_id: &self.panel_id,
            visible: &mut self.visible,
            context_visible: None,
            edge: self.edge,
            background: self.background,
        }
        .handle(action, dispatcher, |next| {
            self.background = next;
            self.background_overridden = true;
        })
    }
}
