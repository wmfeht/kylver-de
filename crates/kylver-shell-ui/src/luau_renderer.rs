// SPDX-License-Identifier: MIT

//! Declarative Luau [`ViewNode`] -> [`rune::El`] renderer built on [`KylverLook`],
//! [`kylver_kit::icons`], [`kylver_kit::panel_ui`], [`kylver_kit::scrollbar`], and
//! [`crate::bar::chrome`].
//!
//! All rendering is 100% GPU-free and supports both [`ComponentHost`] (panels, modals, HUDs,
//! standalone bars) and [`StatusBarState`] (right-zone bar extensions mounted inside `StatusBar`)
//! via the [`LuauHostTarget`] adapter trait.

use crate::bar::chrome::BarMetrics;
use crate::bar::status_bar::{StatusBarActionSink, StatusBarState};
use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::PanelStyle;
use kylver_luau::{ExtensionManager, NodeProps, ViewNode};
use kylver_shell_core::{
    BarEdge, ComponentHost, DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH, ShellAction,
    ShellDispatcher,
};
use rune::{El, el, spacer, text};
use serde_json::Value;
use std::sync::{Arc, Mutex};

mod bar_button;
mod buttons;
mod canvas;
mod choices;
mod content;
mod decode;
mod events;
mod fields;
mod image_node;
mod image_pool;
mod menu;
mod nodes_layout;
mod progress;
mod slider;
mod style;
mod theme;
mod tooltip;

pub use canvas::{CanvasLayer, build_canvas_shape, partition_canvas_layers};
pub use content::build_marquee_loop_spec;
pub use events::{
    DEFAULT_WHEEL_STEP_PX, WheelAccumulator, WheelState, describe_key, key_event_to_json,
    key_event_to_json_with_repeat, merge_event_payload,
};
pub use image_pool::{
    CachedPixels, DEFAULT_IMAGE_POOL_CAPACITY, DEFAULT_IMAGE_POOL_MAX_BYTES, ScaledImagePool,
    ScaledImageStatus, create_image_cache, default_image_cache,
};
pub use slider::snap_slider_value;
pub use style::resolve_spring_spec;
pub use theme::{parse_hex_color, resolve_color, resolve_font_family, resolve_named_icon};
pub use tooltip::{DEFAULT_TOOLTIP_ANCHOR_CAPACITY, TooltipAnchorCache};

use content::render_inline_glyph;
use events::apply_events;
use style::apply_style_only;
use theme::resolve_rune_family;
use tooltip::attach_hover_and_tooltip;

const LOG_TARGET: &str = module_path!();

/// Shared contextual styling and dispatch parameters passed into [`render_view_node`].
pub struct RenderViewCtx<'a> {
    /// Active [`KylverLook`] derived from semantic theme tokens.
    pub look: &'a KylverLook,
    /// Status bar metrics for [`ViewNode::BarIconButton`] sizing.
    pub bar_metrics: BarMetrics,
    /// Active status bar edge orientation.
    pub bar_edge: BarEdge,
    /// Effective status bar thickness in logical pixels (height for horizontal bars, width for
    /// vertical bars).
    pub bar_thickness: f32,
    /// Active floating bar `(margin_x, margin_y)` insets when floating bar mode is enabled.
    pub floating_margins: Option<(f32, f32)>,
    /// Logical `(width, height)` of the host output in Wayland points.
    pub output_size: (f32, f32),
    /// Outward bar shadow/glow bleed expansion in logical pixels.
    pub bleed_px: f32,
    /// Optional connector name of the monitor hosting this surface (e.g. `"DP-1"`).
    pub monitor_name: Option<String>,
    /// Optional Wayland `wl_output` registry global ID hosting this surface.
    pub monitor_global_id: Option<u32>,
    /// Panel corner radius & font scaling parameters.
    pub panel_style: PanelStyle,
    /// `true` when rendering inside a status bar surface.
    pub is_bar: bool,
    /// Bar layout callbacks already include the surface origin in a shared output tree.
    pub output_local_layout: bool,
    /// `true` when rendering inside an anchored popup/panel/modal surface (tooltips place below
    /// and flip above near the bottom monitor edge).
    pub is_panel: bool,
    /// Top-left `(x, y)` origin of a panel surface in output-local logical coordinates.
    pub panel_origin: (f32, f32),
    /// Owning Luau extension identifier.
    pub ext_id: String,
    /// Action sink invoked when interactive controls fire.
    pub action_sink: Arc<dyn LuauActionSink>,
    /// Optional per-surface wheel remainders. Call [`WheelState::finish_frame`] after rendering.
    pub wheel_state: Option<&'a WheelState>,
    /// Optional bounded raster image cache.
    pub image_pool: Option<Arc<ScaledImagePool>>,
    /// Optional bounded LRU cache of raw panel-local tooltip anchor rectangles persisting across
    /// frame rebuilds.
    pub tooltip_anchors: Option<Arc<TooltipAnchorCache>>,
    pub scroll_gutter_px: f32,
    /// Suppresses springs/loops when `true`.
    pub reduce_motion: bool,
    /// Stable prefix prepended to generated element keys.
    pub key_prefix: String,
}

impl<'a> RenderViewCtx<'a> {
    /// Creates a panel/modal/HUD rendering context for `ext_id`.
    #[must_use]
    pub fn panel(
        look: &'a KylverLook,
        ext_id: impl Into<String>,
        action_sink: Arc<dyn LuauActionSink>,
    ) -> Self {
        Self::new(look, ext_id.into(), action_sink, None)
    }

    /// Creates a status bar rendering context for `ext_id`.
    #[must_use]
    pub fn bar(
        look: &'a KylverLook,
        bar_edge: BarEdge,
        bar_metrics: BarMetrics,
        ext_id: impl Into<String>,
        action_sink: Arc<dyn LuauActionSink>,
    ) -> Self {
        Self::new(
            look,
            ext_id.into(),
            action_sink,
            Some((bar_edge, bar_metrics)),
        )
    }

    fn new(
        look: &'a KylverLook,
        id: String,
        action_sink: Arc<dyn LuauActionSink>,
        bar: Option<(BarEdge, BarMetrics)>,
    ) -> Self {
        let is_bar = bar.is_some();
        let (bar_edge, bar_metrics) =
            bar.unwrap_or_else(|| (BarEdge::Top, BarMetrics::from_look(look)));
        let prefix = if is_bar { "luau-bar" } else { "luau" };

        Self {
            look,
            bar_thickness: bar_metrics.bar_thickness(bar_edge),
            bar_metrics,
            bar_edge,
            floating_margins: None,
            output_size: (DEFAULT_OUTPUT_WIDTH, DEFAULT_OUTPUT_HEIGHT),
            bleed_px: 0.0,
            monitor_name: None,
            monitor_global_id: None,
            panel_style: PanelStyle::from_look(look),
            is_bar,
            output_local_layout: false,
            is_panel: !is_bar,
            panel_origin: (0.0, 0.0),
            key_prefix: format!("{prefix}:{id}"),
            ext_id: id,
            action_sink,
            wheel_state: None,
            image_pool: None,
            tooltip_anchors: None,
            scroll_gutter_px: 0.0,
            reduce_motion: !look.animations,
        }
    }

    /// Attaches a bounded [`ScaledImagePool`] for [`ViewNode::Image`] rendering.
    #[must_use]
    pub fn with_image_pool(mut self, pool: Arc<ScaledImagePool>) -> Self {
        self.image_pool = Some(pool);
        self
    }

    /// Overrides the [`PanelStyle`] (corner radius and font scale).
    #[must_use]
    pub fn with_panel_style(mut self, style: PanelStyle) -> Self {
        self.panel_style = style;
        self
    }

    /// Overrides the reduced-motion flag.
    #[must_use]
    pub const fn with_reduce_motion(mut self, reduce: bool) -> Self {
        self.reduce_motion = reduce;
        self
    }

    /// Attaches the host output's connector name and optional Wayland `wl_output` global ID.
    #[must_use]
    pub fn with_monitor(mut self, name: Option<String>, global_id: Option<u32>) -> Self {
        self.monitor_name = name;
        self.monitor_global_id = global_id;
        self
    }

    /// Configures bar surface geometry used to translate bar-local widget rectangles into
    /// output-local logical coordinates.
    #[must_use]
    pub const fn with_bar_geometry(
        mut self,
        bar_thickness: f32,
        floating_margins: Option<(f32, f32)>,
        output_size: (f32, f32),
        bleed_px: f32,
    ) -> Self {
        self.bar_thickness = bar_thickness;
        self.floating_margins = floating_margins;
        self.output_size = output_size;
        self.bleed_px = bleed_px;
        self
    }

    /// Configures panel/modal surface origin and output dimensions used to translate panel-local
    /// widget rectangles into output-local logical coordinates.
    #[must_use]
    pub const fn with_panel_surface(
        mut self,
        is_panel: bool,
        panel_origin: (f32, f32),
        output_size: (f32, f32),
    ) -> Self {
        self.is_panel = is_panel;
        self.panel_origin = panel_origin;
        self.output_size = output_size;
        self
    }

    /// Attaches a shared bounded LRU [`TooltipAnchorCache`] persisting raw panel-local widget
    /// rectangles across frame rebuilds.
    #[must_use]
    pub fn with_tooltip_anchors(mut self, anchors: Arc<TooltipAnchorCache>) -> Self {
        self.tooltip_anchors = Some(anchors);
        self
    }

    #[must_use]
    pub const fn with_scroll_gutter(mut self, gutter_px: f32) -> Self {
        self.scroll_gutter_px = gutter_px;
        self
    }
}

impl ScaledImagePool {
    /// Inserts a pre-built [`CachedPixels`] buffer under `(source, decode_w, decode_h)`.
    pub fn insert_ready(
        &self,
        source: impl Into<String>,
        decode_w: u32,
        decode_h: u32,
        data: CachedPixels,
    ) {
        self.insert_synthetic(source.into(), (decode_w, decode_h), data);
    }
}

/// Host runtime state target capable of receiving [`ShellAction`]s from rendered [`ViewNode`]
/// callbacks.
///
/// Implemented for both [`ComponentHost`] (used by [`kylver_shell_core::ShellComponent`] surfaces)
/// and [`StatusBarState`] (used by [`crate::bar::StatusBar`] right-indicator hooks) so Luau
/// interactive widgets execute callbacks seamlessly in either host runtime.
pub trait LuauHostTarget: 'static {
    /// Emits a [`ShellAction`] to the shell event loop.
    fn emit_shell_action(&mut self, action: ShellAction);

    /// Routes label changes after the current bar hover entry, even for queued hosts.
    fn bar_tooltip_updates(&mut self, dispatcher: ShellDispatcher) -> ShellDispatcher {
        dispatcher
    }
}

impl LuauHostTarget for ComponentHost {
    fn emit_shell_action(&mut self, action: ShellAction) {
        self.dispatch(action);
    }
}

impl LuauHostTarget for StatusBarState {
    fn emit_shell_action(&mut self, action: ShellAction) {
        StatusBarActionSink::emit_action(self, action);
    }

    fn bar_tooltip_updates(&mut self, dispatcher: ShellDispatcher) -> ShellDispatcher {
        self.defer_tooltip_sync(dispatcher)
    }
}

/// Sink receiving declarative [`kylver_luau::ActionRef`] invocations triggered by user interactions on rendered
/// [`ViewNode`] elements.
pub trait LuauActionSink: Send + Sync + 'static {
    /// Dispatches `action_id` with `payload` for `ext_id`.
    fn dispatch_action(&self, ext_id: &str, action_id: &str, payload: Value);
}

/// No-op [`LuauActionSink`] for previews, snapshots, and static rendering.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopActionSink;

impl LuauActionSink for NoopActionSink {
    fn dispatch_action(&self, _ext_id: &str, _action_id: &str, _payload: Value) {}
}

/// Production [`LuauActionSink`] forwarding interactions into [`ExtensionManager::dispatch_action`]
/// and queuing [`ShellAction::RequestRedraw`] on [`ShellDispatcher`].
pub struct ExtensionActionSink {
    extensions: Arc<Mutex<ExtensionManager>>,
    dispatcher: ShellDispatcher,
}

impl std::fmt::Debug for ExtensionActionSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtensionActionSink")
            .finish_non_exhaustive()
    }
}

impl ExtensionActionSink {
    /// Creates a new [`ExtensionActionSink`] targeting `extensions` and `dispatcher`.
    #[must_use]
    pub fn new(extensions: Arc<Mutex<ExtensionManager>>, dispatcher: ShellDispatcher) -> Self {
        Self {
            extensions,
            dispatcher,
        }
    }
}

const INPUT_HANDLE_WAIT: std::time::Duration = std::time::Duration::from_millis(25);

pub(crate) fn try_extension_handle(
    extensions: &Mutex<ExtensionManager>,
    ext_id: &str,
) -> Result<Option<kylver_luau::ExtensionHandle>, ()> {
    match extensions.try_lock() {
        Ok(mgr) => Ok(mgr.extension_handle(ext_id)),
        Err(std::sync::TryLockError::Poisoned(p)) => Ok(p.into_inner().extension_handle(ext_id)),
        Err(std::sync::TryLockError::WouldBlock) => Err(()),
    }
}

// Wait briefly on contention from background event snapshots so discrete user input and action
// clicks are not silently dropped (especially when a modal sets `dismiss_on_escape = false`).
pub(crate) fn try_extension_handle_for_input(
    extensions: &Mutex<ExtensionManager>,
    ext_id: &str,
) -> Result<Option<kylver_luau::ExtensionHandle>, ()> {
    let deadline = std::time::Instant::now() + INPUT_HANDLE_WAIT;
    let mut attempt = 0_u32;
    loop {
        let result = try_extension_handle(extensions, ext_id);
        if result.is_ok() || std::time::Instant::now() >= deadline {
            return result;
        }
        if attempt < 8 {
            std::thread::yield_now();
        } else {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        attempt = attempt.saturating_add(1);
    }
}

impl LuauActionSink for ExtensionActionSink {
    fn dispatch_action(&self, ext_id: &str, action_id: &str, payload: Value) {
        let Ok(Some(handle)) = try_extension_handle_for_input(&self.extensions, ext_id) else {
            return;
        };
        let disp_late = self.dispatcher.clone();
        let completed_ok = handle.dispatch_action_with_timeout(
            action_id.to_owned(),
            payload,
            kylver_luau::DEFAULT_BAR_RENDER_WAIT,
            move || {
                disp_late.dispatch(ShellAction::RequestRedraw);
            },
        );
        if completed_ok {
            self.dispatcher.dispatch(ShellAction::RequestRedraw);
        }
    }
}

fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_owned()
    }
}

#[inline]
const fn finite_or(val: f32, fallback: f32) -> f32 {
    if val.is_finite() { val } else { fallback }
}

#[inline]
fn finite_non_neg(val: f32, fallback: f32) -> f32 {
    if val.is_finite() {
        val.max(0.0)
    } else {
        fallback.max(0.0)
    }
}

#[inline]
fn finite_clamped(val: f32, fallback: f32, lo: f32, hi: f32) -> f32 {
    if val.is_finite() {
        val.clamp(lo, hi)
    } else {
        fallback.clamp(lo, hi)
    }
}

#[inline]
const fn finite_f64_or(val: f64, fallback: f64) -> f64 {
    if val.is_finite() { val } else { fallback }
}

#[inline]
fn finite_f64_clamped(val: f64, fallback: f64, lo: f64, hi: f64) -> f64 {
    if val.is_finite() {
        val.clamp(lo, hi)
    } else {
        fallback.clamp(lo, hi)
    }
}

/// Lowers a declarative [`ViewNode`] tree into a [`rune::El`] targeting [`ComponentHost`].
#[must_use]
pub fn render_view_node(node: &ViewNode, ctx: &RenderViewCtx<'_>) -> El {
    render_view_node_for::<ComponentHost>(node, ctx)
}

/// Lowers a declarative [`ViewNode`] tree into a [`rune::El`] targeting any [`LuauHostTarget`]
/// runtime state `S` (such as [`ComponentHost`] or [`StatusBarState`]).
///
/// Any unexpected panic while lowering a malformed [`ViewNode`] tree is isolated so an extension
/// cannot crash the host shell process.
#[must_use]
pub fn render_view_node_for<S: LuauHostTarget>(node: &ViewNode, ctx: &RenderViewCtx<'_>) -> El {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        render_node_inner::<S>(node, ctx, "root")
    })) {
        Ok(rendered) => rendered,
        Err(panic_payload) => {
            let msg = panic_payload_message(panic_payload.as_ref());
            tracing::error!(
                extension = %ctx.ext_id,
                panic = %msg,
                "isolated panic while lowering Luau ViewNode tree"
            );
            el().key(format!("{}:render-panic", ctx.key_prefix))
                .px(6.0)
                .py(2.0)
                .radius(ctx.look.round(4.0))
                .fill(ctx.look.kit.c.danger.bg)
                .child(
                    text("!")
                        .font(ctx.look.kit.ty.small_medium)
                        .color(ctx.look.text_danger),
                )
        }
    }
}

/// Per-node data borrowed for the duration of lowering, never captured by callbacks.
#[derive(Clone, Copy)]
struct NodeRenderCtx<'a> {
    ctx: &'a RenderViewCtx<'a>,
    props: &'a NodeProps,
    path: &'a str,
}

impl NodeRenderCtx<'_> {
    fn key(self) -> String {
        let Self { props, ctx, path } = self;
        match props.events.key.as_deref().filter(|k| !k.trim().is_empty()) {
            Some(k) => format!("{}:{k}", ctx.key_prefix),
            None => format!("{}:{path}", ctx.key_prefix),
        }
    }

    fn apply<S: LuauHostTarget>(self, node: El) -> El {
        let key = self.key();
        let node = apply_style_only(node.key(&key), &self.props.style, self.ctx);
        apply_events::<S>(node, &self.props.events, self.ctx, &key)
    }

    fn style_control<S: LuauHostTarget>(self, node: El, key: &str) -> El {
        let node = apply_style_only(node, &self.props.style, self.ctx);
        let node = events::attach_collapsed::<S>(node, &self.props.events, self.ctx);
        attach_hover_and_tooltip::<S>(node, &self.props.events, self.ctx, key)
    }
}

fn render_node_inner<S: LuauHostTarget>(
    node: &ViewNode,
    ctx: &RenderViewCtx<'_>,
    path: &str,
) -> El {
    let render = NodeRenderCtx {
        ctx,
        props: node_props(node),
        path,
    };
    let element = match node {
        ViewNode::Row { .. }
        | ViewNode::Col { .. }
        | ViewNode::Box { .. }
        | ViewNode::Scroll { .. } => nodes_layout::container::<S>(render, node),
        ViewNode::Stack { children, .. } => nodes_layout::stack::<S>(render, children),
        ViewNode::Grid {
            columns,
            row_gap,
            col_gap,
            children,
            ..
        } => nodes_layout::grid::<S>(render, *columns, (*row_gap, *col_gap), children),
        ViewNode::Spacer { flex, .. } => {
            let weight = if flex.is_finite() && *flex >= 0.0 {
                *flex
            } else {
                1.0
            };
            let node_el = spacer().grow(weight);
            render.apply::<S>(node_el)
        }

        ViewNode::PanelHero { .. }
        | ViewNode::SectionHeader { .. }
        | ViewNode::Separator { .. } => nodes_layout::heading::<S>(render, node),
        ViewNode::Text { .. }
        | ViewNode::Icon { .. }
        | ViewNode::Dot { .. }
        | ViewNode::Marquee { .. } => content::render_content::<S>(render, node),
        ViewNode::Image { .. } => image_node::render_image::<S>(render, node),
        ViewNode::BarIconButton { .. } => bar_button::render_bar_icon_button::<S>(render, node),
        ViewNode::Canvas {
            width, height, ops, ..
        } => render.apply::<S>(canvas::render(*width, *height, ops, ctx.look)),

        ViewNode::Button { disabled, .. } => buttons::button::<S>(render, node).disabled(*disabled),
        ViewNode::Toggle { .. } => buttons::toggle::<S>(render, node),
        ViewNode::Slider { .. } => slider::slider::<S>(render, node),
        ViewNode::Dropdown { .. } => choices::dropdown::<S>(render, node),
        ViewNode::Segmented { .. } => choices::segmented::<S>(render, node),
        ViewNode::TextField { .. } => fields::text_field::<S>(render, node),
        ViewNode::NumberField { .. } => fields::number_field::<S>(render, node),
        ViewNode::Progress { .. } => progress::progress::<S>(render, node),
        ViewNode::MenuRow { .. } => menu::menu_row::<S>(render, node),
    };
    if let Some(label) = &render.props.events.a11y_label {
        element.label(label)
    } else {
        element
    }
}

fn node_props(node: &ViewNode) -> &NodeProps {
    match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Spacer { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Grid { props, .. }
        | ViewNode::Box { props, .. }
        | ViewNode::BarIconButton { props, .. }
        | ViewNode::Text { props, .. }
        | ViewNode::Icon { props, .. }
        | ViewNode::Marquee { props, .. }
        | ViewNode::Image { props, .. }
        | ViewNode::Dot { props, .. }
        | ViewNode::Button { props, .. }
        | ViewNode::Toggle { props, .. }
        | ViewNode::Slider { props, .. }
        | ViewNode::Dropdown { props, .. }
        | ViewNode::Segmented { props, .. }
        | ViewNode::TextField { props, .. }
        | ViewNode::NumberField { props, .. }
        | ViewNode::Progress { props, .. }
        | ViewNode::PanelHero { props, .. }
        | ViewNode::SectionHeader { props, .. }
        | ViewNode::Separator { props, .. }
        | ViewNode::MenuRow { props, .. }
        | ViewNode::Canvas { props, .. } => props,
    }
}

#[cfg(test)]
mod tests;
