//! Standalone Luau modal overlay surface ([`LuauModalSurface`]) with [`KeyboardMode::Exclusive`],
//! dimmed backdrop scrim, outside-click and Escape dismissal, [`ModalPlacement`] geometry, and
//! [`ModalChrome`] framing.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use kylver_kit::panel_ui::{PanelStyle, panel_card_frame_with_effects};
use kylver_luau::{ExtensionManager, ModalChrome, ModalCtx, ModalPlacement, ModalSpec};
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::ServiceSlice;
use kylver_shell_core::{
    ActiveModal, ActiveModalState, ComponentHost, KeyboardMode, LUAU_MODAL_SURFACE_ID, LogicalRect,
    PanelRole, ShellAction, ShellComponent, ShellDispatcher, SurfaceContext, SurfaceLayer,
    SurfacePlacement, SurfaceSpec,
};
use rune::{Color, Cx, El, Key, KeyEvent, Tx, col, el};

use crate::luau_renderer::{
    ExtensionActionSink, LuauActionSink, RenderViewCtx, ScaledImagePool, default_image_cache,
    key_event_to_json, render_view_node,
};

/// Slices subscribed to by [`LuauModalSurface`].
pub const LUAU_MODAL_SLICES: &[ServiceSlice] = &ServiceSlice::ALL;

#[derive(Clone, Copy, Debug)]
struct ModalConstraints {
    mon_width: f32,
    mon_height: f32,
    max_width: f32,
    max_height: f32,
    explicit_width: Option<f32>,
    explicit_height: Option<f32>,
}

fn resolve_modal_constraints(spec: &ModalSpec, output_size: (f32, f32)) -> ModalConstraints {
    let mon_width = if output_size.0.is_finite() {
        output_size.0.max(320.0)
    } else {
        1920.0
    };
    let mon_height = if output_size.1.is_finite() {
        output_size.1.max(240.0)
    } else {
        1080.0
    };
    let max_w_frac = if spec.max_width_fraction.is_finite() {
        spec.max_width_fraction.clamp(0.1, 1.0)
    } else {
        0.9
    };
    let max_h_frac = if spec.max_height_fraction.is_finite() {
        spec.max_height_fraction.clamp(0.1, 1.0)
    } else {
        0.9
    };
    let max_width = (mon_width * max_w_frac).max(240.0).min(mon_width);
    let max_height = (mon_height * max_h_frac).max(160.0).min(mon_height);
    let explicit_width = spec
        .width
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(240.0, max_width));
    let explicit_height = spec
        .height
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(160.0, max_height));

    ModalConstraints {
        mon_width,
        mon_height,
        max_width,
        max_height,
        explicit_width,
        explicit_height,
    }
}

/// Computes the output-local modal frame rectangle for `spec` on `output_size`.
///
/// When `spec.width` or `spec.height` is omitted, that dimension resolves to the maximum allowed
/// envelope from `max_width_fraction` / `max_height_fraction` so unsized modals (such as frameless
/// carousels) are not constrained to an undersized fixed fallback.
#[must_use]
pub fn resolve_modal_rect(spec: &ModalSpec, output_size: (f32, f32)) -> LogicalRect {
    let c = resolve_modal_constraints(spec, output_size);
    match spec.placement {
        ModalPlacement::Fullscreen => LogicalRect {
            x: 0.0,
            y: 0.0,
            width: c.mon_width,
            height: c.mon_height,
        },
        ModalPlacement::Center => {
            let w = c.explicit_width.unwrap_or(c.max_width);
            let h = c.explicit_height.unwrap_or(c.max_height);
            LogicalRect {
                x: ((c.mon_width - w) * 0.5).max(0.0),
                y: ((c.mon_height - h) * 0.5).max(0.0),
                width: w,
                height: h,
            }
        }
        ModalPlacement::TopDock => {
            let w = c.explicit_width.unwrap_or(c.max_width);
            let h = c.explicit_height.unwrap_or(c.max_height);
            LogicalRect {
                x: ((c.mon_width - w) * 0.5).max(0.0),
                y: 44.0_f32.min((c.mon_height - h).max(0.0)),
                width: w,
                height: h,
            }
        }
        ModalPlacement::BottomDock => {
            let w = c.explicit_width.unwrap_or(c.max_width);
            let h = c.explicit_height.unwrap_or(c.max_height);
            LogicalRect {
                x: ((c.mon_width - w) * 0.5).max(0.0),
                y: (c.mon_height - h - 24.0).max(0.0),
                width: w,
                height: h,
            }
        }
    }
}

#[derive(Clone, Debug)]
struct CachedModalContext {
    has_context: bool,
    output_name: String,
    output_size: (f32, f32),
    scale: f64,
    font_scale: f32,
    corner_radius: f32,
    reduce_motion: bool,
    is_light: bool,
}

impl Default for CachedModalContext {
    fn default() -> Self {
        Self {
            has_context: false,
            output_name: "primary".to_owned(),
            output_size: (1920.0, 1080.0),
            scale: 1.0,
            font_scale: 1.0,
            corner_radius: 10.0,
            reduce_motion: false,
            is_light: false,
        }
    }
}

fn parse_modal_command_args(raw: Option<&str>, requested: &str) -> serde_json::Value {
    let mut map = match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => serde_json::Map::new(),
        Some(text) => match serde_json::from_str::<serde_json::Value>(text) {
            Ok(serde_json::Value::Object(obj)) => obj,
            Ok(serde_json::Value::Null) => serde_json::Map::new(),
            Ok(other) => {
                tracing::warn!(
                    modal = requested,
                    kind = ?other,
                    "luau-modal command arguments must be a JSON object; falling back to empty object"
                );
                serde_json::Map::new()
            }
            Err(err) => {
                tracing::warn!(
                    modal = requested,
                    error = %err,
                    "invalid JSON arguments for luau-modal command; falling back to empty object"
                );
                serde_json::Map::new()
            }
        },
    };

    map.entry("_command".to_owned())
        .or_insert_with(|| serde_json::Value::String(requested.to_owned()));

    serde_json::Value::Object(map)
}

/// Exclusive-keyboard modal overlay surface (`panel_id = "luau-modal"`) rendering the currently
/// active [`kylver_luau::ExtensionKind::Modal`] extension.
pub struct LuauModalSurface {
    extensions: Arc<Mutex<ExtensionManager>>,
    active_modal: ActiveModalState,
    image_pool: Arc<ScaledImagePool>,
    last_active_ext: Arc<Mutex<Option<String>>>,
    dispatcher: ShellDispatcher,
    open_generation: u64,
    last_context: Mutex<CachedModalContext>,
    has_rendered_modal: AtomicBool,
}

impl std::fmt::Debug for LuauModalSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LuauModalSurface")
            .field("is_open", &self.active_modal.is_open())
            .finish_non_exhaustive()
    }
}

impl LuauModalSurface {
    /// Creates a new [`LuauModalSurface`] wired to shared extension and modal state.
    #[must_use]
    pub fn new(
        extensions: Arc<Mutex<ExtensionManager>>,
        active_modal: ActiveModalState,
        dispatcher: ShellDispatcher,
    ) -> Self {
        Self {
            extensions,
            active_modal,
            image_pool: default_image_cache(),
            last_active_ext: Arc::new(Mutex::new(None)),
            dispatcher,
            open_generation: 0,
            last_context: Mutex::new(CachedModalContext::default()),
            has_rendered_modal: AtomicBool::new(false),
        }
    }

    /// Synchronizes `last_active_ext` against `next_ext`, deterministically clearing
    /// [`Self::image_pool`] whenever an active modal closes (`Some(_) -> None`) or switches to a
    /// different modal (`Some(a) -> Some(b)`).
    fn sync_image_pool_for_modal(&self, next_ext: Option<&str>) {
        let mut last = self
            .last_active_ext
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let switching = match (last.as_deref(), next_ext) {
            (Some(prev), Some(next)) => prev != next,
            _ => false,
        };
        if next_ext.is_none() || switching {
            self.image_pool.clear();
        }
        *last = next_ext.map(str::to_owned);
    }

    fn record_context(&self, ctx: &SurfaceContext) {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        let panel_style = PanelStyle::from_look(&look);
        let output_size = ctx.output_size();
        let mut cached = self
            .last_context
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cached.has_context = true;
        cached.output_name = ctx.output_name().unwrap_or("primary").to_owned();
        cached.output_size = (
            if output_size.0.is_finite() {
                output_size.0.max(1.0)
            } else {
                1920.0
            },
            if output_size.1.is_finite() {
                output_size.1.max(1.0)
            } else {
                1080.0
            },
        );
        cached.scale = if ctx.scale.is_finite() && ctx.scale > 0.0 {
            f64::from(ctx.scale)
        } else {
            1.0
        };
        cached.font_scale = panel_style.font_scale;
        cached.corner_radius = panel_style.corner_radius;
        cached.reduce_motion = !look.animations;
        cached.is_light = ctx.snapshot.theme.tokens.is_light;
    }

    fn cached_context(&self) -> CachedModalContext {
        self.last_context
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn dismiss_active(&self, reason: &str, dispatcher: &ShellDispatcher) {
        if let Some(closed) = self.active_modal.clear() {
            let mut mgr = self
                .extensions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                mgr.on_modal_close(&closed.ext_id, reason);
            }))
            .is_err()
            {
                tracing::error!(
                    extension = %closed.ext_id,
                    reason = reason,
                    "isolated panic inside Luau extension on_modal_close"
                );
            }
            drop(mgr);
            self.sync_image_pool_for_modal(None);
            dispatcher.dispatch(ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned()));
            dispatcher.dispatch(ShellAction::RequestRedraw);
        } else {
            self.sync_image_pool_for_modal(None);
        }
    }
}

impl ShellComponent for LuauModalSurface {
    fn spec(&self) -> SurfaceSpec {
        SurfaceSpec {
            panel_id: LUAU_MODAL_SURFACE_ID.to_owned(),
            role: PanelRole::Modal,
            layer: SurfaceLayer::Overlay,
            placement: SurfacePlacement::FullScreen,
            exclusive_zone: None,
            keyboard_mode: KeyboardMode::Exclusive,
            initially_visible: false,
            glass_blur_px: 18,
            glass_opacity_u8: 238,
        }
    }

    fn interested_slices(&self) -> &'static [ServiceSlice] {
        LUAU_MODAL_SLICES
    }

    fn glass_spec(&self, ctx: &SurfaceContext) -> PanelGlassSpec {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        crate::panel_glass_spec_from_look(&look)
    }

    fn font_families(&self, ctx: &SurfaceContext) -> Option<(String, String)> {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        Some(crate::shell_font_families_for_look(&look, None))
    }

    fn on_show(&mut self) {
        self.has_rendered_modal.store(false, Ordering::Release);
        self.open_generation = self.open_generation.saturating_add(1);
    }

    fn on_hide(&mut self) {
        self.has_rendered_modal.store(false, Ordering::Release);
        self.sync_image_pool_for_modal(None);
    }

    fn on_context(&mut self, ctx: &SurfaceContext) {
        self.record_context(ctx);
        let current = self.active_modal.get();
        self.sync_image_pool_for_modal(current.as_ref().map(|m| m.ext_id.as_str()));
    }

    fn on_command(
        &mut self,
        action: &str,
        args: &[String],
        dispatcher: &ShellDispatcher,
    ) -> Result<serde_json::Value, String> {
        match action {
            "close" | "hide" => {
                self.dismiss_active("command", dispatcher);
                Ok(serde_json::json!({ "visible": false }))
            }
            "open" | "show" | "toggle" => {
                let requested = args
                    .first()
                    .map(String::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| format!("luau-modal `{action}` requires a modal ID"))?;
                let is_toggle = action == "toggle";
                let (resolved_id, spec) = {
                    let mgr = self
                        .extensions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let resolved = mgr
                        .resolve_modal_id(requested)
                        .ok_or_else(|| format!("unknown modal `{requested}`"))?;
                    let spec = mgr.modal_spec(&resolved).unwrap_or_default();
                    (resolved, spec)
                };

                let same_toggle_target = self.active_modal.get().is_some_and(|current| {
                    if current.ext_id != resolved_id {
                        return false;
                    }
                    if requested == resolved_id {
                        return true;
                    }
                    match current
                        .args
                        .get("_command")
                        .and_then(serde_json::Value::as_str)
                    {
                        Some(active_cmd) => active_cmd == requested,
                        None => true,
                    }
                });

                if is_toggle && same_toggle_target {
                    self.dismiss_active("toggle", dispatcher);
                    return Ok(serde_json::json!({
                        "modal_id": resolved_id,
                        "visible": false,
                    }));
                }

                let parsed_args =
                    parse_modal_command_args(args.get(1).map(String::as_str), requested);
                let cached = self.cached_context();
                let previous = self.active_modal.set(ActiveModal {
                    ext_id: resolved_id.clone(),
                    args: parsed_args.clone(),
                    monitor: cached.has_context.then(|| cached.output_name.clone()),
                    spec,
                });

                if previous
                    .as_ref()
                    .is_some_and(|prev| prev.ext_id != resolved_id)
                {
                    self.image_pool.clear();
                }
                self.sync_image_pool_for_modal(Some(&resolved_id));

                self.open_generation = self.open_generation.saturating_add(1);
                let modal_ctx = ModalCtx {
                    monitor_name: cached.output_name,
                    monitor_width: cached.output_size.0.round().max(1.0) as u32,
                    monitor_height: cached.output_size.1.round().max(1.0) as u32,
                    scale: cached.scale,
                    font_scale: cached.font_scale,
                    corner_radius: cached.corner_radius,
                    reduce_motion: cached.reduce_motion,
                    is_light: cached.is_light,
                    args: parsed_args.clone(),
                    open_generation: self.open_generation,
                };
                {
                    let mut mgr = self
                        .extensions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(prev) = previous
                        && prev.ext_id != resolved_id
                        && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            mgr.on_modal_close(&prev.ext_id, "replaced");
                        }))
                        .is_err()
                    {
                        tracing::error!(
                            extension = %prev.ext_id,
                            "isolated panic inside Luau extension on_modal_close(replaced)"
                        );
                    }
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let _ = mgr.on_modal_open(&resolved_id, parsed_args, &modal_ctx);
                    }))
                    .is_err()
                    {
                        tracing::error!(
                            extension = %resolved_id,
                            "isolated panic inside Luau extension on_modal_open"
                        );
                    }
                }
                dispatcher.dispatch(ShellAction::ShowPanel(LUAU_MODAL_SURFACE_ID.to_owned()));
                dispatcher.dispatch(ShellAction::RequestRedraw);
                Ok(serde_json::json!({
                    "modal_id": resolved_id,
                    "visible": true,
                }))
            }
            other => Err(format!("unsupported luau-modal command `{other}`")),
        }
    }

    fn on_key(
        &mut self,
        ctx: &SurfaceContext,
        key: &KeyEvent,
        _tx: &mut Tx,
        dispatcher: &ShellDispatcher,
    ) -> bool {
        self.record_context(ctx);
        let Some(modal) = self.active_modal.get() else {
            self.sync_image_pool_for_modal(None);
            return false;
        };
        self.sync_image_pool_for_modal(Some(&modal.ext_id));

        let handled = {
            let mut mgr = self
                .extensions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                mgr.on_modal_key(&modal.ext_id, key_event_to_json(key))
            })) {
                Ok(h) => h,
                Err(_) => {
                    tracing::error!(
                        extension = %modal.ext_id,
                        "isolated panic inside Luau extension on_modal_key"
                    );
                    false
                }
            }
        };
        let after_key_modal = self.active_modal.get();
        self.sync_image_pool_for_modal(after_key_modal.as_ref().map(|m| m.ext_id.as_str()));
        if handled {
            dispatcher.dispatch(ShellAction::RequestRedraw);
            return true;
        }

        if key.key == Key::Escape && modal.spec.dismiss_on_escape {
            self.dismiss_active("escape", dispatcher);
            return true;
        }
        false
    }

    fn view(&self, ctx: &SurfaceContext, _cx: &mut Cx<ComponentHost>) -> El {
        self.record_context(ctx);
        let Some(modal) = self.active_modal.get() else {
            self.has_rendered_modal.store(false, Ordering::Release);
            self.sync_image_pool_for_modal(None);
            if ctx.visible {
                self.dispatcher
                    .dispatch(ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned()));
            }
            return el().key("luau-modal-empty").w_full().h_full();
        };
        self.sync_image_pool_for_modal(Some(&modal.ext_id));

        let look = crate::look_from_snapshot(&ctx.snapshot);
        let panel_style = PanelStyle::from_look(&look);
        let output_size = ctx.output_size();
        let constraints = resolve_modal_constraints(&modal.spec, output_size);

        let modal_ctx = ModalCtx {
            monitor_name: ctx.output_name().unwrap_or("primary").to_owned(),
            monitor_width: output_size.0.round().max(1.0) as u32,
            monitor_height: output_size.1.round().max(1.0) as u32,
            scale: f64::from(ctx.scale),
            font_scale: panel_style.font_scale,
            corner_radius: panel_style.corner_radius,
            reduce_motion: !look.animations,
            is_light: ctx.snapshot.theme.tokens.is_light,
            args: modal.args.clone(),
            open_generation: self.open_generation,
        };

        let maybe_node = {
            let mut mgr = self
                .extensions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                mgr.render_modal(&modal.ext_id, &modal_ctx)
            })) {
                Ok(node) => node,
                Err(_) => {
                    tracing::error!(
                        extension = %modal.ext_id,
                        "isolated panic inside Luau extension render_modal"
                    );
                    None
                }
            }
        };

        let Some(view_node) = maybe_node else {
            self.has_rendered_modal.store(false, Ordering::Release);
            if ctx.visible {
                self.dismiss_active("render_empty", &self.dispatcher);
            }
            return el().key("luau-modal-empty").w_full().h_full();
        };
        self.has_rendered_modal.store(true, Ordering::Release);

        let action_sink: Arc<dyn LuauActionSink> = Arc::new(ExtensionActionSink::new(
            Arc::clone(&self.extensions),
            self.dispatcher.clone(),
        ));
        let render_ctx = RenderViewCtx::panel(&look, modal.ext_id.clone(), action_sink)
            .with_image_pool(Arc::clone(&self.image_pool))
            .with_panel_style(panel_style);

        let dock_margin = match modal.spec.placement {
            ModalPlacement::TopDock => 44.0_f32.min(
                (constraints.mon_height - constraints.explicit_height.unwrap_or(160.0)).max(0.0),
            ),
            ModalPlacement::BottomDock => 24.0_f32.min(
                (constraints.mon_height - constraints.explicit_height.unwrap_or(160.0)).max(0.0),
            ),
            ModalPlacement::Center | ModalPlacement::Fullscreen => 0.0,
        };
        let effective_max_h = match modal.spec.placement {
            ModalPlacement::TopDock | ModalPlacement::BottomDock => constraints
                .max_height
                .min((constraints.mon_height - dock_margin).max(160.0)),
            ModalPlacement::Center | ModalPlacement::Fullscreen => constraints.max_height,
        };

        let body = render_view_node(&view_node, &render_ctx);
        let framed = match (modal.spec.placement, modal.spec.chrome) {
            (ModalPlacement::Fullscreen, ModalChrome::Card) => panel_card_frame_with_effects(
                &format!("luau-modal-card:{}", modal.ext_id),
                &modal.ext_id,
                constraints.mon_width,
                panel_style.corner_radius,
                1.0,
                &look,
                Some(&look.effects),
                [body],
            )
            .w_full()
            .h_full()
            .on_background_press(|_host: &mut ComponentHost| {}),
            (ModalPlacement::Fullscreen, ModalChrome::Frameless) => col()
                .key(format!("luau-modal-frameless:{}", modal.ext_id))
                .w_full()
                .h_full()
                .on_background_press(|_host: &mut ComponentHost| {})
                .child(body),
            (_, ModalChrome::Card) => {
                let mut card = panel_card_frame_with_effects(
                    &format!("luau-modal-card:{}", modal.ext_id),
                    &modal.ext_id,
                    constraints.explicit_width.unwrap_or(constraints.max_width),
                    panel_style.corner_radius,
                    1.0,
                    &look,
                    Some(&look.effects),
                    [body],
                )
                .max_w(constraints.max_width)
                .max_h(effective_max_h)
                .on_background_press(|_host: &mut ComponentHost| {});
                if constraints.explicit_width.is_none() {
                    card = card.w_fit().min_w(240.0_f32.min(constraints.max_width));
                }
                if let Some(h) = constraints.explicit_height {
                    card = card.h(h.min(effective_max_h));
                }
                card
            }
            (_, ModalChrome::Frameless) => {
                let mut frame = col()
                    .key(format!("luau-modal-frameless:{}", modal.ext_id))
                    .max_w(constraints.max_width)
                    .max_h(effective_max_h)
                    .on_background_press(|_host: &mut ComponentHost| {})
                    .child(body);
                if let Some(w) = constraints.explicit_width {
                    frame = frame.w(w);
                } else {
                    frame = frame.w_fit().items_center();
                }
                if let Some(h) = constraints.explicit_height {
                    frame = frame.h(h.min(effective_max_h));
                }
                frame
            }
        };

        let scrim_color = if modal.spec.backdrop_dim {
            look.fill.panel_scrim
        } else {
            Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }
        };

        let mut backdrop = el()
            .key("luau-modal-backdrop")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(scrim_color);

        if modal.spec.dismiss_on_outside_click {
            let modal_state = self.active_modal.clone();
            let exts = Arc::clone(&self.extensions);
            let pool = Arc::clone(&self.image_pool);
            let last_ext = Arc::clone(&self.last_active_ext);
            backdrop = backdrop.on_press(move |host: &mut ComponentHost| {
                if let Some(closed) = modal_state.clear() {
                    let mut mgr = exts
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        mgr.on_modal_close(&closed.ext_id, "outside_click");
                    }))
                    .is_err()
                    {
                        tracing::error!(
                            extension = %closed.ext_id,
                            "isolated panic inside Luau extension on_modal_close(outside_click)"
                        );
                    }
                    drop(mgr);
                    pool.clear();
                    *last_ext
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                    host.dispatch(ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned()));
                    host.dispatch(ShellAction::RequestRedraw);
                }
            });
        }

        let mut pos = el()
            .key(format!("luau-modal-pos:{}", modal.ext_id))
            .child(framed);

        let root = match modal.spec.placement {
            ModalPlacement::Fullscreen => {
                pos = pos.w_full().h_full();
                col().key("luau-modal-root").w_full().h_full()
            }
            ModalPlacement::Center => col().key("luau-modal-root").w_full().h_full().center(),
            ModalPlacement::TopDock => {
                pos = pos.mt(dock_margin);
                col()
                    .key("luau-modal-root")
                    .w_full()
                    .h_full()
                    .items_center()
                    .justify_start()
            }
            ModalPlacement::BottomDock => {
                pos = pos.mb(dock_margin);
                col()
                    .key("luau-modal-root")
                    .w_full()
                    .h_full()
                    .items_center()
                    .justify_end()
            }
        };

        root.child(backdrop).child(pos)
    }

    fn has_custom_input_region(&self) -> bool {
        true
    }

    fn input_region(
        &self,
        ctx: &SurfaceContext,
        elements: &[rune::ElementInfo],
    ) -> Option<Vec<LogicalRect>> {
        if !ctx.visible
            || !self.active_modal.is_open()
            || !self.has_rendered_modal.load(Ordering::Acquire)
        {
            return Some(Vec::new());
        }
        let has_rendered_backdrop = elements
            .iter()
            .any(|el| el.key.as_deref() == Some("luau-modal-backdrop"));
        if has_rendered_backdrop {
            None
        } else {
            Some(Vec::new())
        }
    }
}

impl Drop for LuauModalSurface {
    fn drop(&mut self) {
        self.image_pool.clear();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use kylver_luau::NoopHostBridge;
    use kylver_services::ServiceHub;
    use kylver_shell_core::{ActiveModal, ComponentPanelDriver, PanelDriver};
    use serde_json::json;
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn luau_modal_surface_renders_with_exclusive_keys_and_dismisses_on_escape() {
        let tmp = TempDir::new().expect("tempdir");
        let ext_dir = tmp.path().join("theme-picker");
        std::fs::create_dir_all(&ext_dir).expect("mkdir");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            r#"
id = "test.picker"
name = "Picker"
version = "0.1.0"
kinds = ["modal"]

[modal]
placement = "center"
width = 480
height = 360
chrome = "card"
dismiss_on_escape = true
dismiss_on_outside_click = true
"#,
        )
        .expect("manifest");
        std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local ext = {}
function ext.render_modal(_state, _ctx)
    return ui.col({
        ui.panel_hero({ title = "Theme Picker" }),
        ui.text("Select a preset")
    })
end
return ext
"#,
        )
        .expect("script");

        let mut mgr = ExtensionManager::with_dirs(
            Arc::new(NoopHostBridge),
            Some(tmp.path().to_path_buf()),
            None,
        );
        assert!(mgr.discover_and_load().is_empty());
        let spec = mgr.modal_spec("test.picker").expect("modal spec");

        let active_modal = ActiveModalState::new();
        active_modal.set(ActiveModal {
            ext_id: "test.picker".to_owned(),
            args: json!({}),
            monitor: None,
            spec,
        });

        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        let surface = LuauModalSurface::new(
            Arc::new(Mutex::new(mgr)),
            active_modal.clone(),
            dispatcher.clone(),
        );
        assert_eq!(surface.spec().keyboard_mode, KeyboardMode::Exclusive);
        assert_eq!(surface.spec().role, PanelRole::Modal);

        let hub = ServiceHub::offline();
        let snap = Arc::new(hub.snapshot());
        let ctx = SurfaceContext::new(
            LUAU_MODAL_SURFACE_ID,
            snap,
            None,
            (1440.0, 900.0),
            1.0,
            true,
        );
        let mut driver = ComponentPanelDriver::new(Box::new(surface), ctx, dispatcher.clone())
            .expect("create modal driver");
        let meta = driver
            .step_frame(0.0, &dispatcher)
            .expect("step modal")
            .expect("commit");
        assert!(meta.instance_count > 0);

        driver.on_keyboard_enter();
        assert!(driver.on_key(KeyEvent::from(Key::Escape), true, false, &dispatcher));
        let _ = driver
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("step after escape");
        assert!(!active_modal.is_open());
        assert_eq!(
            rx.try_recv().expect("hide modal"),
            ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned())
        );
    }

    #[test]
    fn luau_modal_interior_click_does_not_dismiss_while_backdrop_click_does() {
        let tmp = TempDir::new().expect("tempdir");
        let ext_dir = tmp.path().join("theme-picker");
        std::fs::create_dir_all(&ext_dir).expect("mkdir");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            r#"
id = "test.picker"
name = "Picker"
version = "0.1.0"
kinds = ["modal"]

[modal]
placement = "center"
width = 480
height = 360
chrome = "card"
dismiss_on_escape = true
dismiss_on_outside_click = true
"#,
        )
        .expect("manifest");
        std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local ext = {}
function ext.render_modal(_state, _ctx)
    return ui.col({
        ui.panel_hero({ title = "Theme Picker" }),
        ui.text("Non-interactive body area")
    })
end
return ext
"#,
        )
        .expect("script");

        let mut mgr = ExtensionManager::with_dirs(
            Arc::new(NoopHostBridge),
            Some(tmp.path().to_path_buf()),
            None,
        );
        assert!(mgr.discover_and_load().is_empty());
        let spec = mgr.modal_spec("test.picker").expect("modal spec");
        let modal_rect = resolve_modal_rect(&spec, (1440.0, 900.0));

        let active_modal = ActiveModalState::new();
        active_modal.set(ActiveModal {
            ext_id: "test.picker".to_owned(),
            args: json!({}),
            monitor: None,
            spec,
        });

        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        let surface = LuauModalSurface::new(
            Arc::new(Mutex::new(mgr)),
            active_modal.clone(),
            dispatcher.clone(),
        );
        let hub = ServiceHub::offline();
        let snap = Arc::new(hub.snapshot());
        let ctx = SurfaceContext::new(
            LUAU_MODAL_SURFACE_ID,
            snap,
            None,
            (1440.0, 900.0),
            1.0,
            true,
        );
        let mut driver = ComponentPanelDriver::new(Box::new(surface), ctx, dispatcher.clone())
            .expect("create modal driver");
        let _ = driver
            .step_frame(0.0, &dispatcher)
            .expect("initial modal frame");

        // Click inside the modal card on static text -> must NOT dismiss.
        let inside_x = modal_rect.x + 24.0;
        let inside_y = modal_rect.y + 24.0;
        driver.on_pointer_move(inside_x, inside_y);
        driver.on_pointer_button(inside_x, inside_y, rune::PointerButton::Primary, true);
        driver.on_pointer_button(inside_x, inside_y, rune::PointerButton::Primary, false);
        let _ = driver
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("step after interior modal click");
        assert!(
            active_modal.is_open(),
            "clicking inside modal card must not dismiss modal"
        );
        assert!(rx.try_recv().is_err());

        // Click outside on the dimmed backdrop -> must dismiss.
        driver.on_pointer_move(20.0, 20.0);
        driver.on_pointer_button(20.0, 20.0, rune::PointerButton::Primary, true);
        driver.on_pointer_button(20.0, 20.0, rune::PointerButton::Primary, false);
        let _ = driver
            .step_frame(2.0 / 60.0, &dispatcher)
            .expect("step after backdrop modal click");
        assert!(!active_modal.is_open());
        assert_eq!(
            rx.try_recv().expect("hide modal from backdrop"),
            ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned())
        );
    }

    #[test]
    fn luau_modal_on_command_passes_parsed_json_args_command_alias_and_live_context() {
        let tmp = TempDir::new().expect("tempdir");
        let ext_dir = tmp.path().join("menu-dialog");
        std::fs::create_dir_all(&ext_dir).expect("mkdir");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            r#"
id = "test.menu-dialog"
name = "Menu Dialog"
version = "0.1.0"
kinds = ["modal"]
capabilities = ["ipc"]

[modal]
placement = "center"
chrome = "card"
commands = ["menu-dialog", "menu.confirm", "menu.power"]
"#,
        )
        .expect("manifest");
        std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local M = {}

function M.init(_ctx)
    return { last_args = nil, last_ctx = nil, open_count = 0, close_count = 0 }
end

function M.on_open(state, args, modal_ctx)
    state.open_count = state.open_count + 1
    state.last_args = args
    state.last_ctx = {
        monitor_name = modal_ctx.monitor_name,
        monitor_width = modal_ctx.monitor_width,
        monitor_height = modal_ctx.monitor_height,
        scale = modal_ctx.scale,
        corner_radius = modal_ctx.corner_radius,
        reduce_motion = modal_ctx.reduce_motion,
        is_light = modal_ctx.is_light,
        args = modal_ctx.args,
    }
    return { cancel = false }
end

function M.on_close(state, _reason)
    state.close_count = state.close_count + 1
end

function M.render_modal(_state, _ctx)
    return ui.col({ ui.text("menu") })
end

function M.on_ipc(state, action, _args)
    if action == "state" then
        return {
            open_count = state.open_count,
            close_count = state.close_count,
            last_args = state.last_args,
            last_ctx = state.last_ctx,
        }
    end
    return nil
end

return M
"#,
        )
        .expect("script");

        let mut mgr = ExtensionManager::with_dirs(
            Arc::new(NoopHostBridge),
            Some(tmp.path().to_path_buf()),
            None,
        );
        assert!(mgr.discover_and_load().is_empty());
        let exts = Arc::new(Mutex::new(mgr));
        let active_modal = ActiveModalState::new();
        let (tx, _rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        let surface =
            LuauModalSurface::new(Arc::clone(&exts), active_modal.clone(), dispatcher.clone());

        let hub = ServiceHub::offline();
        let initial_ctx = SurfaceContext::new(
            LUAU_MODAL_SURFACE_ID,
            Arc::new(hub.snapshot()),
            None,
            (1280.0, 720.0),
            1.0,
            false,
        );
        let mut driver =
            ComponentPanelDriver::new(Box::new(surface), initial_ctx, dispatcher.clone())
                .expect("create modal driver");

        // Push updated output/theme/motion context via PanelDriver::on_context BEFORE any step_frame/view.
        let mut snap = hub.snapshot();
        snap.theme.tokens.is_light = true;
        snap.theme.tokens.motion.animations_enabled = false;
        let output = kylver_shell_core::OutputInfo::new(7, "DP-2", 2560.0, 1440.0, 1.5, 144_000);
        let ctx = SurfaceContext::new(
            LUAU_MODAL_SURFACE_ID,
            Arc::new(snap),
            Some(output),
            (2560.0, 1440.0),
            1.5,
            false,
        );
        driver.on_context(&ctx);

        let open_args = vec![
            "menu.confirm".to_owned(),
            r#"{"session_action":"reboot","countdown_secs":12,"default_focus":"cancel"}"#
                .to_owned(),
        ];
        let res = driver
            .on_command("open", &open_args, &dispatcher)
            .expect("open menu.confirm");
        assert_eq!(res["modal_id"], json!("test.menu-dialog"));
        assert_eq!(res["visible"], json!(true));

        let active = active_modal.get().expect("active modal");
        assert_eq!(active.args["session_action"], json!("reboot"));
        assert_eq!(active.args["countdown_secs"], json!(12));
        assert_eq!(active.args["default_focus"], json!("cancel"));
        assert_eq!(active.args["_command"], json!("menu.confirm"));

        let state = exts
            .lock()
            .expect("lock")
            .on_ipc("test.menu-dialog", "state", Vec::new())
            .expect("ipc state");
        assert_eq!(state["open_count"], json!(1));
        assert_eq!(state["last_args"]["session_action"], json!("reboot"));
        assert_eq!(state["last_args"]["_command"], json!("menu.confirm"));
        assert_eq!(state["last_ctx"]["monitor_name"], json!("DP-2"));
        assert_eq!(state["last_ctx"]["monitor_width"], json!(2560));
        assert_eq!(state["last_ctx"]["monitor_height"], json!(1440));
        assert_eq!(state["last_ctx"]["scale"], json!(1.5));
        assert_eq!(state["last_ctx"]["is_light"], json!(true));
        assert_eq!(state["last_ctx"]["reduce_motion"], json!(true));
        assert_eq!(state["last_ctx"]["args"]["_command"], json!("menu.confirm"));

        // Toggle with a DIFFERENT command alias ("menu.power") switches cleanly with its JSON args.
        let toggle_power_args = vec![
            "menu.power".to_owned(),
            r#"{"countdown_secs":5}"#.to_owned(),
        ];
        let res_power = driver
            .on_command("toggle", &toggle_power_args, &dispatcher)
            .expect("toggle menu.power");
        assert_eq!(res_power["visible"], json!(true));
        let state_power = exts
            .lock()
            .expect("lock")
            .on_ipc("test.menu-dialog", "state", Vec::new())
            .expect("ipc state power");
        assert_eq!(state_power["open_count"], json!(2));
        assert_eq!(state_power["last_args"]["_command"], json!("menu.power"));
        assert_eq!(state_power["last_args"]["countdown_secs"], json!(5));

        // Repeat toggle on the same alias ("menu.power") dismisses cleanly.
        let res_close = driver
            .on_command("toggle", &toggle_power_args, &dispatcher)
            .expect("toggle close menu.power");
        assert_eq!(res_close["visible"], json!(false));
        assert!(!active_modal.is_open());

        // Updating context while hidden refreshes live metrics for the next open (still zero step_frame).
        let mut snap2 = hub.snapshot();
        snap2.theme.tokens.is_light = false;
        snap2.theme.tokens.motion.animations_enabled = true;
        let output2 =
            kylver_shell_core::OutputInfo::new(9, "HDMI-A-1", 3840.0, 2160.0, 2.0, 60_000);
        let ctx2 = SurfaceContext::new(
            LUAU_MODAL_SURFACE_ID,
            Arc::new(snap2),
            Some(output2),
            (3840.0, 2160.0),
            2.0,
            false,
        );
        driver.on_context(&ctx2);

        // Invalid JSON falls back cleanly to `{ "_command": "menu.power" }` without panicking
        // and delivers the updated hidden-time context metrics.
        let invalid_args = vec!["menu.power".to_owned(), "{not-valid-json".to_owned()];
        let res_invalid = driver
            .on_command("toggle", &invalid_args, &dispatcher)
            .expect("toggle invalid json fallback");
        assert_eq!(res_invalid["visible"], json!(true));
        let active_invalid = active_modal.get().expect("active modal after fallback");
        assert_eq!(active_invalid.args, json!({ "_command": "menu.power" }));
        let state_reopen = exts
            .lock()
            .expect("lock")
            .on_ipc("test.menu-dialog", "state", Vec::new())
            .expect("ipc state reopen");
        assert_eq!(state_reopen["last_ctx"]["monitor_name"], json!("HDMI-A-1"));
        assert_eq!(state_reopen["last_ctx"]["monitor_width"], json!(3840));
        assert_eq!(state_reopen["last_ctx"]["monitor_height"], json!(2160));
        assert_eq!(state_reopen["last_ctx"]["scale"].as_f64(), Some(2.0));
        assert_eq!(state_reopen["last_ctx"]["is_light"], json!(false));
        assert_eq!(state_reopen["last_ctx"]["reduce_motion"], json!(false));
    }

    #[test]
    fn luau_modal_evicts_scaled_image_pool_on_close_and_modal_switch() {
        let tmp = TempDir::new().expect("tempdir");

        let img_a = tmp.path().join("thumb-a.png");
        let img_b = tmp.path().join("thumb-b.png");
        image::RgbaImage::from_pixel(16, 16, image::Rgba([220, 80, 60, 255]))
            .save(&img_a)
            .expect("save thumb-a.png");
        image::RgbaImage::from_pixel(16, 16, image::Rgba([60, 140, 220, 255]))
            .save(&img_b)
            .expect("save thumb-b.png");

        let modal_a_dir = tmp.path().join("modal-a");
        std::fs::create_dir_all(&modal_a_dir).expect("mkdir modal-a");
        std::fs::write(
            modal_a_dir.join("manifest.toml"),
            r#"
id = "test.modal-a"
name = "Modal A"
version = "0.1.0"
kinds = ["modal"]

[modal]
placement = "center"
width = 360
height = 240
dismiss_on_escape = true
dismiss_on_outside_click = true
"#,
        )
        .expect("manifest a");
        std::fs::write(
            modal_a_dir.join("init.luau"),
            format!(
                r#"
local M = {{}}
function M.render_modal(_state, _ctx)
    return ui.col({{
        ui.image({{ source = "{path}", width = 64, height = 64 }}),
        ui.text("Modal A")
    }})
end
return M
"#,
                path = img_a.display()
            ),
        )
        .expect("script a");

        let modal_b_dir = tmp.path().join("modal-b");
        std::fs::create_dir_all(&modal_b_dir).expect("mkdir modal-b");
        std::fs::write(
            modal_b_dir.join("manifest.toml"),
            r#"
id = "test.modal-b"
name = "Modal B"
version = "0.1.0"
kinds = ["modal"]

[modal]
placement = "center"
width = 360
height = 240
dismiss_on_escape = true
dismiss_on_outside_click = true
"#,
        )
        .expect("manifest b");
        std::fs::write(
            modal_b_dir.join("init.luau"),
            format!(
                r#"
local M = {{}}
function M.render_modal(_state, _ctx)
    return ui.col({{
        ui.image({{ source = "{path}", width = 64, height = 64 }}),
        ui.text("Modal B")
    }})
end
return M
"#,
                path = img_b.display()
            ),
        )
        .expect("script b");

        let mut mgr = ExtensionManager::with_dirs(
            Arc::new(NoopHostBridge),
            Some(tmp.path().to_path_buf()),
            None,
        );
        assert!(mgr.discover_and_load().is_empty());

        let exts = Arc::new(Mutex::new(mgr));
        let active_modal = ActiveModalState::new();
        let (tx, _rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        let surface =
            LuauModalSurface::new(Arc::clone(&exts), active_modal.clone(), dispatcher.clone());
        let pool = Arc::clone(&surface.image_pool);

        let hub = ServiceHub::offline();
        let ctx = SurfaceContext::new(
            LUAU_MODAL_SURFACE_ID,
            Arc::new(hub.snapshot()),
            None,
            (1280.0, 720.0),
            1.0,
            true,
        );
        let mut driver = ComponentPanelDriver::new(Box::new(surface), ctx, dispatcher.clone())
            .expect("create modal driver");

        // 1. Open modal A and render -> image_pool populates.
        driver
            .on_command("open", &["test.modal-a".to_owned()], &dispatcher)
            .expect("open modal A");
        let _ = driver.step_frame(0.0, &dispatcher).expect("render modal A");
        assert!(
            !pool.is_empty(),
            "image_pool should contain cached entry while modal A is active"
        );

        // 2. Switch directly modal A -> modal B -> image_pool is evicted immediately on switch.
        driver
            .on_command("open", &["test.modal-b".to_owned()], &dispatcher)
            .expect("switch to modal B");
        assert_eq!(
            pool.len(),
            0,
            "switching modal A -> modal B must clear stale modal A thumbnails immediately"
        );
        let _ = driver
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("render modal B");
        assert!(
            !pool.is_empty(),
            "image_pool should populate for modal B after render"
        );

        // 3. Dismiss via Escape -> image_pool.len() == 0 immediately.
        driver.on_keyboard_enter();
        assert!(driver.on_key(KeyEvent::from(Key::Escape), true, false, &dispatcher));
        let _ = driver
            .step_frame(1.5 / 60.0, &dispatcher)
            .expect("step after Escape");
        assert!(!active_modal.is_open(), "modal B should close on Escape");
        assert_eq!(
            pool.len(),
            0,
            "image_pool must be empty immediately after Escape dismissal"
        );

        // 4. Re-open modal A, render, then close via `close` command -> image_pool.len() == 0.
        driver
            .on_command("open", &["test.modal-a".to_owned()], &dispatcher)
            .expect("reopen modal A");
        let _ = driver
            .step_frame(2.0 / 60.0, &dispatcher)
            .expect("rerender modal A");
        assert!(!pool.is_empty());
        driver
            .on_command("close", &[], &dispatcher)
            .expect("close modal A");
        assert_eq!(
            pool.len(),
            0,
            "image_pool must be empty immediately after close command"
        );

        // 5. Re-open modal A, render, then simulate external close (as on Apply / shell.modal.close()
        //    which clears active_modal and triggers HidePanel -> set_visible(false) -> on_hide) -> image_pool.len() == 0.
        driver.set_visible(true);
        driver
            .on_command("open", &["test.modal-a".to_owned()], &dispatcher)
            .expect("reopen modal A for external close");
        let _ = driver
            .step_frame(3.0 / 60.0, &dispatcher)
            .expect("render modal A for external close");
        assert!(!pool.is_empty());
        let _ = active_modal.clear();
        driver.set_visible(false);
        assert_eq!(
            pool.len(),
            0,
            "image_pool must be empty immediately on on_hide after modal close"
        );

        // 6. External active_modal clear followed by a context update / redraw also evicts.
        driver.set_visible(true);
        driver
            .on_command("open", &["test.modal-a".to_owned()], &dispatcher)
            .expect("reopen modal A for context-sync close");
        let _ = driver
            .step_frame(4.0 / 60.0, &dispatcher)
            .expect("render modal A for context-sync close");
        assert!(!pool.is_empty());
        let _ = active_modal.clear();
        let next_ctx = SurfaceContext::new(
            LUAU_MODAL_SURFACE_ID,
            Arc::new(hub.snapshot()),
            None,
            (1280.0, 720.0),
            1.0,
            true,
        );
        driver.on_context(&next_ctx);
        assert_eq!(
            pool.len(),
            0,
            "image_pool must be empty immediately when active_modal transitions Some(_)->None externally"
        );

        hub.stop();
    }

    struct PickerMockBridge {
        wallpapers: Vec<serde_json::Value>,
        themes: Vec<serde_json::Value>,
    }

    impl kylver_luau::HostBridge for PickerMockBridge {
        fn service_call(
            &self,
            _ext_id: &str,
            domain: kylver_luau::ServiceDomain,
            method: &str,
            _params: serde_json::Value,
        ) -> kylver_luau::HostResult<serde_json::Value> {
            match (domain, method) {
                (kylver_luau::ServiceDomain::Theme, "backgrounds") => {
                    Ok(serde_json::Value::Array(self.wallpapers.clone()))
                }
                (kylver_luau::ServiceDomain::Theme, "list") => {
                    Ok(serde_json::Value::Array(self.themes.clone()))
                }
                (kylver_luau::ServiceDomain::Theme, "prefetch_thumbnails") => {
                    Ok(json!({ "ok": true }))
                }
                (kylver_luau::ServiceDomain::Power, "capabilities") => Ok(json!({
                    "can_lock": true,
                    "can_logout": true,
                    "can_suspend": true,
                    "can_reboot": true,
                    "can_shutdown": true,
                })),
                (kylver_luau::ServiceDomain::Compositor, "keybinds") => Ok(json!([
                    {
                        "id": "kb.launcher",
                        "keys": "Super+Space",
                        "label": "Open Launcher",
                        "description": "Toggle the Start Menu launcher",
                        "category": "Shell & Apps",
                        "overridden": false,
                    },
                    {
                        "id": "kb.wallpaper",
                        "keys": "Super+Shift+W",
                        "label": "Wallpaper Picker",
                        "description": "Open the wallpaper coverflow modal",
                        "category": "System & Overlays",
                        "overridden": false,
                    }
                ])),
                _ => Ok(serde_json::Value::Null),
            }
        }
    }

    fn test_component_host_view(host: &ComponentHost, cx: &mut Cx<ComponentHost>) -> El {
        host.component.view(&host.ctx, cx)
    }

    struct ModalLayoutHarness {
        runtime: kylver_shell_core::CpuPanelRuntime<ComponentHost>,
        dispatcher: ShellDispatcher,
        glass: kylver_protocol::shm_ring::PanelGlassSpec,
    }

    impl ModalLayoutHarness {
        fn new(
            surface: LuauModalSurface,
            initial_ctx: SurfaceContext,
            dispatcher: ShellDispatcher,
        ) -> Self {
            let glass = surface.spec().glass_spec();
            let logical_size = initial_ctx.logical_size;
            let scale = initial_ctx.scale;
            let mut component: Box<dyn ShellComponent> = Box::new(surface);
            component.on_context(&initial_ctx);
            let host = ComponentHost::new(component, initial_ctx, dispatcher.clone());
            let runtime = kylver_shell_core::CpuPanelRuntime::new(
                LUAU_MODAL_SURFACE_ID,
                host,
                test_component_host_view,
                logical_size,
                scale,
            )
            .expect("create modal CpuPanelRuntime");
            Self {
                runtime,
                dispatcher,
                glass,
            }
        }

        fn set_viewport_and_context(&mut self, ctx: SurfaceContext) {
            self.runtime.set_viewport(ctx.logical_size, ctx.scale);
            let _ = self.runtime.update_state(|host, _tx| {
                host.ctx = ctx;
                host.component.on_context(&host.ctx);
                true
            });
        }

        fn open_modal(&mut self, args: &[String]) {
            let dispatcher = self.dispatcher.clone();
            let mut result = None;
            let _ = self.runtime.update_state(|host, _tx| {
                result = Some(host.component.on_command("open", args, &dispatcher));
                true
            });
            let res = result
                .expect("command executed")
                .unwrap_or_else(|e| panic!("open modal {args:?} failed: {e}"));
            assert_eq!(res["visible"], json!(true));
        }

        fn step(&mut self, dt: f64) {
            let _ = self
                .runtime
                .step_frame(dt, self.glass)
                .expect("step modal frame");
        }

        fn settle_and_step(&mut self) {
            self.runtime.runtime_mut().settle_all();
            self.runtime.mark_dirty();
            self.step(1.0 / 60.0);
        }

        fn click(&mut self, x: f32, y: f32) {
            self.runtime.pointer_move(x, y);
            self.runtime
                .pointer_button(x, y, rune::PointerButton::Primary, true);
            self.runtime
                .pointer_button(x, y, rune::PointerButton::Primary, false);
            self.step(1.0 / 60.0);
        }

        fn element_info(&self, key: &str) -> rune::ElementInfo {
            self.runtime
                .runtime()
                .elements()
                .into_iter()
                .find(|el| el.key.as_deref() == Some(key) && !el.exiting)
                .unwrap_or_else(|| {
                    let keys: Vec<String> = self
                        .runtime
                        .runtime()
                        .elements()
                        .into_iter()
                        .filter_map(|e| e.key)
                        .collect();
                    panic!("missing element `{key}`; present keys: {keys:?}")
                })
        }

        fn element_rect(&self, key: &str) -> [f32; 4] {
            self.element_info(key).rect
        }

        fn element_target(&self, key: &str) -> [f32; 4] {
            self.element_info(key).target
        }
    }

    fn bundled_extensions_dir() -> std::path::PathBuf {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")
    }

    fn assert_centered_in_viewport(
        label: &str,
        rect: [f32; 4],
        viewport: (f32, f32),
        tolerance: f32,
    ) {
        let [x, y, w, h] = rect;
        assert!(
            w > 0.0 && h > 0.0,
            "{label}: expected positive dimensions, got rect={rect:?}"
        );
        assert!(
            x >= -tolerance
                && y >= -tolerance
                && x + w <= viewport.0 + tolerance
                && y + h <= viewport.1 + tolerance,
            "{label}: rect={rect:?} overflowed viewport={viewport:?}"
        );
        let center_x = x + w * 0.5;
        let center_y = y + h * 0.5;
        let expected_cx = viewport.0 * 0.5;
        let expected_cy = viewport.1 * 0.5;
        assert!(
            (center_x - expected_cx).abs() <= tolerance,
            "{label}: horizontally off-center: rect={rect:?} center_x={center_x} expected={expected_cx} viewport={viewport:?}"
        );
        assert!(
            (center_y - expected_cy).abs() <= tolerance,
            "{label}: vertically off-center: rect={rect:?} center_y={center_y} expected={expected_cy} viewport={viewport:?}"
        );
    }

    fn sample_wallpapers() -> Vec<serde_json::Value> {
        (1..=5)
            .map(|i| {
                json!({
                    "path": format!("/nonexistent/wallpaper-{i}.png"),
                    "filename": format!("wallpaper-{i}.png"),
                    "label": format!("Wallpaper {i}"),
                    "theme_slug": "tokyo-night",
                    "is_user": false,
                    "is_video": false,
                    "is_active": i == 3,
                    "width": 1920,
                    "height": 1080,
                    "file_size": 128_000,
                })
            })
            .collect()
    }

    fn sample_themes() -> Vec<serde_json::Value> {
        ["tokyo-night", "catppuccin", "gruvbox", "nord", "rose-pine"]
            .into_iter()
            .enumerate()
            .map(|(idx, slug)| {
                json!({
                    "slug": slug,
                    "name": slug,
                    "dir": format!("/nonexistent/themes/{slug}"),
                    "is_user": false,
                    "is_stock": true,
                    "deletable": false,
                    "is_active": idx == 2,
                    "is_light": false,
                    "background_count": 1,
                    "palette": {
                        "background": "#1a1b26",
                        "foreground": "#c0caf5",
                        "accent": "#7aa2f7",
                    },
                })
            })
            .collect()
    }

    #[test]
    fn wallpaper_and_theme_pickers_are_centered_across_standard_and_hidpi_viewports() {
        let bridge = Arc::new(PickerMockBridge {
            wallpapers: sample_wallpapers(),
            themes: sample_themes(),
        });
        let mut mgr = ExtensionManager::with_dirs(bridge, Some(bundled_extensions_dir()), None);
        let errs = mgr.discover_and_load();
        assert!(errs.is_empty(), "bundled extension load errors: {errs:?}");

        let exts = Arc::new(Mutex::new(mgr));
        let active_modal = ActiveModalState::new();
        let (tx, _rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        let surface =
            LuauModalSurface::new(Arc::clone(&exts), active_modal.clone(), dispatcher.clone());

        let hub = ServiceHub::offline();
        let mut snap = hub.snapshot();
        snap.theme.tokens.motion.animations_enabled = false;
        let snap = Arc::new(snap);

        let initial_output =
            kylver_shell_core::OutputInfo::new(1, "DP-1", 1920.0, 1080.0, 1.0, 60_000);
        let initial_ctx = SurfaceContext::new(
            LUAU_MODAL_SURFACE_ID,
            Arc::clone(&snap),
            Some(initial_output),
            (1920.0, 1080.0),
            1.0,
            true,
        );
        let mut harness = ModalLayoutHarness::new(surface, initial_ctx, dispatcher);

        // Standard 1080p, 1440p @ 1.5x (logical 1707x960 and 2560x1440), and 4K @ 2.0x / 1.0x.
        let viewports = [
            ("1080p@1x", "DP-1", (1920.0_f32, 1080.0_f32), 1.0_f32),
            ("1440p@1.5x-logical", "DP-2", (1707.0, 960.0), 1.5),
            ("1440p@1.5x-native", "DP-2", (2560.0, 1440.0), 1.5),
            ("4K@2x-logical", "HDMI-A-1", (1920.0, 1080.0), 2.0),
            ("4K@1x-native", "HDMI-A-1", (3840.0, 2160.0), 1.0),
        ];

        for (tag, out_name, size, scale) in viewports {
            let output =
                kylver_shell_core::OutputInfo::new(1, out_name, size.0, size.1, scale, 60_000);
            let ctx = SurfaceContext::new(
                LUAU_MODAL_SURFACE_ID,
                Arc::clone(&snap),
                Some(output),
                size,
                scale,
                true,
            );
            harness.set_viewport_and_context(ctx);

            for (modal_id, frame_key, stage_key) in [
                (
                    "kylver.wallpaper-picker",
                    "luau-modal-frameless:kylver.wallpaper-picker",
                    "luau:kylver.wallpaper-picker:wp-carousel-stage",
                ),
                (
                    "kylver.theme-picker",
                    "luau-modal-frameless:kylver.theme-picker",
                    "luau:kylver.theme-picker:theme-carousel-stage",
                ),
            ] {
                harness.open_modal(&[modal_id.to_owned()]);
                harness.step(1.0 / 60.0);

                // Immediate layout target must already be centered on frame 0.
                assert_centered_in_viewport(
                    &format!("{modal_id} target ({tag})"),
                    harness.element_target(frame_key),
                    size,
                    1.5,
                );

                // Settled rendered rect must match target and keep the full carousel stage centered.
                harness.settle_and_step();
                let frame_rect = harness.element_rect(frame_key);
                let stage_rect = harness.element_rect(stage_key);

                assert_centered_in_viewport(
                    &format!("{modal_id} frame ({tag})"),
                    frame_rect,
                    size,
                    1.5,
                );
                assert!(
                    (stage_rect[0] + stage_rect[2] * 0.5 - size.0 * 0.5).abs() <= 1.5,
                    "{modal_id} stage ({tag}) horizontally off-center: stage={stage_rect:?} viewport={size:?}"
                );
                assert!(
                    stage_rect[0] >= -1.0 && stage_rect[0] + stage_rect[2] <= size.0 + 1.0,
                    "{modal_id} stage ({tag}) overflowed viewport horizontally: stage={stage_rect:?} viewport={size:?}"
                );
                // Frame width must match the carousel stage width (not the legacy 560px fallback).
                assert!(
                    (frame_rect[2] - stage_rect[2]).abs() <= 2.0 && frame_rect[2] > 1000.0,
                    "{modal_id} frame ({tag}) width should hug carousel stage: frame={frame_rect:?} stage={stage_rect:?}"
                );
            }
        }

        hub.stop();
    }

    #[test]
    fn frameless_pickers_dismiss_on_scrim_click_and_preserve_on_interior_click() {
        let bridge = Arc::new(PickerMockBridge {
            wallpapers: sample_wallpapers(),
            themes: sample_themes(),
        });
        let mut mgr = ExtensionManager::with_dirs(bridge, Some(bundled_extensions_dir()), None);
        assert!(mgr.discover_and_load().is_empty());

        let exts = Arc::new(Mutex::new(mgr));
        let active_modal = ActiveModalState::new();
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        let surface =
            LuauModalSurface::new(Arc::clone(&exts), active_modal.clone(), dispatcher.clone());

        let hub = ServiceHub::offline();
        let mut snap = hub.snapshot();
        snap.theme.tokens.motion.animations_enabled = false;
        let output = kylver_shell_core::OutputInfo::new(1, "DP-1", 1920.0, 1080.0, 1.0, 60_000);
        let ctx = SurfaceContext::new(
            LUAU_MODAL_SURFACE_ID,
            Arc::new(snap),
            Some(output),
            (1920.0, 1080.0),
            1.0,
            true,
        );
        let mut harness = ModalLayoutHarness::new(surface, ctx, dispatcher);

        for (modal_id, frame_key) in [
            (
                "kylver.wallpaper-picker",
                "luau-modal-frameless:kylver.wallpaper-picker",
            ),
            (
                "kylver.theme-picker",
                "luau-modal-frameless:kylver.theme-picker",
            ),
        ] {
            harness.open_modal(&[modal_id.to_owned()]);
            harness.step(1.0 / 60.0);
            while rx.try_recv().is_ok() {}

            let frame_rect = harness.element_rect(frame_key);
            assert_centered_in_viewport(modal_id, frame_rect, (1920.0, 1080.0), 1.5);

            // Click on non-interactive bottom-right corner inside the frameless wrapper
            // (well beyond the legacy 560px wrapper edge) -> must NOT dismiss.
            let inside_x = frame_rect[0] + frame_rect[2] - 8.0;
            let inside_y = frame_rect[1] + frame_rect[3] - 4.0;
            harness.click(inside_x, inside_y);
            assert!(
                active_modal.is_open(),
                "{modal_id}: clicking inside centered frameless modal at ({inside_x}, {inside_y}) must not dismiss"
            );

            // Click outside on the dimmed scrim (top, left, and right margins) -> must dismiss.
            let scrim_points = [
                ("top", 960.0_f32, (frame_rect[1] * 0.5).max(8.0)),
                ("left", (frame_rect[0] * 0.5).max(4.0), 540.0),
                (
                    "right",
                    (frame_rect[0]
                        + frame_rect[2]
                        + (1920.0 - (frame_rect[0] + frame_rect[2])) * 0.5)
                        .min(1916.0),
                    540.0,
                ),
            ];
            for (side, scrim_x, scrim_y) in scrim_points {
                if !active_modal.is_open() {
                    harness.open_modal(&[modal_id.to_owned()]);
                    harness.step(1.0 / 60.0);
                    harness.settle_and_step();
                    while rx.try_recv().is_ok() {}
                }
                harness.click(scrim_x, scrim_y);
                assert!(
                    !active_modal.is_open(),
                    "{modal_id}: clicking {side} scrim at ({scrim_x}, {scrim_y}) must dismiss"
                );
                let mut saw_hide = false;
                while let Ok(action) = rx.try_recv() {
                    if action == ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned()) {
                        saw_hide = true;
                    }
                }
                assert!(
                    saw_hide,
                    "{modal_id}: {side} scrim click must dispatch HidePanel"
                );
            }
        }

        hub.stop();
    }

    #[test]
    fn card_modals_with_intrinsic_and_explicit_sizes_are_centered_vertically_and_horizontally() {
        let bridge = Arc::new(PickerMockBridge {
            wallpapers: Vec::new(),
            themes: Vec::new(),
        });
        let mut mgr = ExtensionManager::with_dirs(bridge, Some(bundled_extensions_dir()), None);
        assert!(mgr.discover_and_load().is_empty());

        let exts = Arc::new(Mutex::new(mgr));
        let active_modal = ActiveModalState::new();
        let (tx, _rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        let surface =
            LuauModalSurface::new(Arc::clone(&exts), active_modal.clone(), dispatcher.clone());

        let hub = ServiceHub::offline();
        let mut snap = hub.snapshot();
        snap.theme.tokens.motion.animations_enabled = false;
        let snap = Arc::new(snap);
        let output = kylver_shell_core::OutputInfo::new(2, "DP-2", 1920.0, 1080.0, 1.5, 60_000);
        let ctx = SurfaceContext::new(
            LUAU_MODAL_SURFACE_ID,
            Arc::clone(&snap),
            Some(output),
            (1920.0, 1080.0),
            1.5,
            true,
        );
        let mut harness = ModalLayoutHarness::new(surface, ctx, dispatcher);

        // `kylver.menu-dialog` omits manifest width/height and sizes itself per mode:
        // power = 380px inner, confirm = 400px inner, keybindings = 740px inner (+30px card chrome).
        for (alias, min_expected_w, max_expected_w) in [
            ("menu.power", 390.0_f32, 430.0_f32),
            ("menu.confirm", 410.0, 450.0),
            ("menu.keybindings", 750.0, 790.0),
        ] {
            harness.open_modal(&[alias.to_owned(), "{}".to_owned()]);
            harness.step(1.0 / 60.0);
            assert_centered_in_viewport(
                &format!("{alias} target"),
                harness.element_target("luau-modal-card:kylver.menu-dialog"),
                (1920.0, 1080.0),
                1.5,
            );
            harness.settle_and_step();

            let card_rect = harness.element_rect("luau-modal-card:kylver.menu-dialog");
            assert_centered_in_viewport(alias, card_rect, (1920.0, 1080.0), 1.5);
            assert!(
                card_rect[2] >= min_expected_w && card_rect[2] <= max_expected_w,
                "{alias}: expected intrinsic card width in [{min_expected_w}, {max_expected_w}], got {card_rect:?}"
            );
        }

        // `kylver.wallpaper-picker` empty state (0 wallpapers) must also center cleanly.
        harness.open_modal(&["kylver.wallpaper-picker".to_owned()]);
        harness.step(1.0 / 60.0);
        let empty_rect = harness.element_rect("luau-modal-frameless:kylver.wallpaper-picker");
        assert_centered_in_viewport(
            "wallpaper-picker empty state",
            empty_rect,
            (1920.0, 1080.0),
            1.5,
        );

        // Explicit-width + auto-height bundled card modals must honor explicit widths and center
        // both horizontally and vertically according to their intrinsic content heights.
        for (modal_id, expected_w) in [
            ("kylver.polkit", 420.0_f32),
            ("kylver.emojis", 480.0),
            ("kylver.portal-picker", 560.0),
            ("kylver.clipboard", 680.0),
        ] {
            harness.open_modal(&[modal_id.to_owned()]);
            harness.step(1.0 / 60.0);
            harness.settle_and_step();
            let card_rect = harness.element_rect(&format!("luau-modal-card:{modal_id}"));
            assert_centered_in_viewport(modal_id, card_rect, (1920.0, 1080.0), 1.5);
            assert!(
                (card_rect[2] - expected_w).abs() <= 1.0,
                "{modal_id} must honor explicit width {expected_w}: {card_rect:?}"
            );
        }

        hub.stop();
    }

    #[test]
    fn explicit_sized_and_docked_modal_placements_and_resolve_modal_rect() {
        let tmp = TempDir::new().expect("tempdir");
        for (dir_name, id, placement, extra) in [
            (
                "center-fixed",
                "test.center-fixed",
                "center",
                "width = 480\nheight = 360",
            ),
            (
                "top-dock",
                "test.top-dock",
                "top-dock",
                "width = 500\nheight = 240",
            ),
            (
                "bottom-dock",
                "test.bottom-dock",
                "bottom-dock",
                "width = 520\nheight = 200",
            ),
            ("fullscreen", "test.fullscreen", "fullscreen", ""),
        ] {
            let ext_dir = tmp.path().join(dir_name);
            std::fs::create_dir_all(&ext_dir).expect("mkdir");
            std::fs::write(
                ext_dir.join("manifest.toml"),
                format!(
                    r#"
id = "{id}"
name = "{id}"
version = "0.1.0"
kinds = ["modal"]

[modal]
placement = "{placement}"
chrome = "card"
{extra}
"#
                ),
            )
            .expect("manifest");
            std::fs::write(
                ext_dir.join("init.luau"),
                r#"
local M = {}
function M.render_modal(_state, _ctx)
    return ui.col({ ui.text("Modal Body") })
end
return M
"#,
            )
            .expect("script");
        }

        let mut mgr = ExtensionManager::with_dirs(
            Arc::new(NoopHostBridge),
            Some(tmp.path().to_path_buf()),
            None,
        );
        assert!(mgr.discover_and_load().is_empty());

        let exts = Arc::new(Mutex::new(mgr));
        let active_modal = ActiveModalState::new();
        let (tx, _rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        let surface =
            LuauModalSurface::new(Arc::clone(&exts), active_modal.clone(), dispatcher.clone());

        let hub = ServiceHub::offline();
        let ctx = SurfaceContext::new(
            LUAU_MODAL_SURFACE_ID,
            Arc::new(hub.snapshot()),
            None,
            (1440.0, 900.0),
            1.0,
            true,
        );
        let mut harness = ModalLayoutHarness::new(surface, ctx, dispatcher);

        // 1. Explicit Center 480x360 on 1440x900 -> [480, 270, 480, 360].
        harness.open_modal(&["test.center-fixed".to_owned()]);
        harness.step(1.0 / 60.0);
        let center_rect = harness.element_rect("luau-modal-card:test.center-fixed");
        assert_centered_in_viewport("center-fixed", center_rect, (1440.0, 900.0), 1.0);
        assert!((center_rect[2] - 480.0).abs() <= 1.0 && (center_rect[3] - 360.0).abs() <= 1.0);

        // 2. TopDock 500x240 -> horizontally centered, y = 44.0.
        harness.open_modal(&["test.top-dock".to_owned()]);
        harness.step(1.0 / 60.0);
        let top_rect = harness.element_rect("luau-modal-card:test.top-dock");
        assert!((top_rect[0] + top_rect[2] * 0.5 - 720.0).abs() <= 1.0);
        assert!(
            (top_rect[1] - 44.0).abs() <= 1.0,
            "top-dock should sit 44px from top: {top_rect:?}"
        );

        // 3. BottomDock 520x200 -> horizontally centered, bottom 24px above viewport bottom.
        harness.open_modal(&["test.bottom-dock".to_owned()]);
        harness.step(1.0 / 60.0);
        let bot_rect = harness.element_rect("luau-modal-card:test.bottom-dock");
        assert!((bot_rect[0] + bot_rect[2] * 0.5 - 720.0).abs() <= 1.0);
        assert!(
            ((bot_rect[1] + bot_rect[3]) - (900.0 - 24.0)).abs() <= 1.0,
            "bottom-dock should sit 24px above bottom: {bot_rect:?}"
        );

        // 4. Fullscreen -> covers full [0, 0, 1440, 900].
        harness.open_modal(&["test.fullscreen".to_owned()]);
        harness.step(1.0 / 60.0);
        let fs_rect = harness.element_rect("luau-modal-card:test.fullscreen");
        assert!(
            fs_rect[0].abs() <= 1.0
                && fs_rect[1].abs() <= 1.0
                && (fs_rect[2] - 1440.0).abs() <= 1.0
                && (fs_rect[3] - 900.0).abs() <= 1.0,
            "fullscreen modal must span viewport: {fs_rect:?}"
        );

        // 5. `resolve_modal_rect` returns max-fraction envelope when width/height are omitted.
        let unsized_spec = ModalSpec {
            placement: ModalPlacement::Center,
            width: None,
            height: None,
            max_width_fraction: 0.94,
            max_height_fraction: 0.85,
            chrome: ModalChrome::Frameless,
            ..ModalSpec::default()
        };
        let env_rect = resolve_modal_rect(&unsized_spec, (1920.0, 1080.0));
        assert!((env_rect.width - 1920.0 * 0.94).abs() <= 0.1);
        assert!((env_rect.height - 1080.0 * 0.85).abs() <= 0.1);
        assert!((env_rect.x + env_rect.width * 0.5 - 960.0).abs() <= 0.1);
        assert!((env_rect.y + env_rect.height * 0.5 - 540.0).abs() <= 0.1);

        hub.stop();
    }

    /// Rasterizes the live `CpuPanelRuntime` scene through Rune's CPU reference painter
    /// (`rune::render::cpu_boot::paint`, which samples `runtime.images`) and returns tightly
    /// packed RGBA8 pixels `(width * height * 4)`.
    fn rasterize_modal_rgba(harness: &ModalLayoutHarness, width: u32, height: u32) -> Vec<u8> {
        let rt = harness.runtime.runtime();
        let scene = rune::render::cpu_boot::Scene::new(
            &rt.instances,
            &rt.text.atlas,
            &rt.images,
            (width, height),
            [0.0, 0.0, 0.0, 1.0],
        )
        .fade_stops(rt.fade_stops())
        .srgb_blend(rt.srgb_blend())
        .font_smoothing(rt.font_smoothing())
        .degraded(true);

        let mut bgra = vec![0_u8; (width as usize) * (height as usize) * 4];
        let mut target = rune::render::cpu_boot::Target::new(&mut bgra, width, height);
        let _report = rune::render::cpu_boot::paint(&scene, &mut target, 1)
            .expect("cpu_boot paint modal scene");
        for px in bgra.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        bgra
    }

    #[test]
    fn wallpaper_picker_discovers_thumbnails_fallbacks_and_renders_vivid_wallpaper_pixels() {
        use kylver_protocol::shm_ring::ShmRingReader;
        use kylver_services::ServicePaths;
        use kylver_shell_core::{PopupCoordinator, RealHostBridge};
        use rune::render::KIND_IMAGE;

        let tmp = TempDir::new().expect("tempdir");
        let paths = ServicePaths::in_dir(tmp.path());
        let wp_dir = tmp.path().join("config/wallpapers");
        std::fs::create_dir_all(&wp_dir).expect("mkdir wallpapers");

        // 1. Standard local PNG wallpaper (vivid magenta: R~235, G~35, B~195).
        let small_wp = wp_dir.join("01-vivid-magenta.png");
        let small_img = image::RgbaImage::from_pixel(320, 180, image::Rgba([235, 35, 195, 255]));
        small_img.save(&small_wp).expect("save small png");

        // 2. Large (> 1 MiB) and high-resolution (> 4096px wide, 5K-class 4480x2520) noisy PNG
        //    wallpaper in vivid emerald green (R~20..50, G~210..245, B~40..70) so it exceeds
        //    both `LARGE_IMAGE_BYTES` (1 MiB) and the old 4096px `MAX_DECODE_SOURCE_DIMENSION`!
        let large_wp = wp_dir.join("02-large-emerald.png");
        let mut large_img = image::RgbaImage::new(4480, 2520);
        let mut rng: u32 = 0x1234_5678;
        for px in large_img.pixels_mut() {
            rng = rng.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let n = (rng >> 24) as u8;
            *px = image::Rgba([
                20 + (n & 0x1f),
                205 + ((n >> 3) & 0x2f),
                40 + (n & 0x1f),
                255,
            ]);
        }
        large_img.save(&large_wp).expect("save large high-res png");
        let large_size = std::fs::metadata(&large_wp).expect("stat large").len();
        assert!(
            large_size > 1_048_576,
            "large wallpaper must exceed 1 MiB LARGE_IMAGE_BYTES gate, got {large_size} bytes"
        );

        let hub = ServiceHub::with_paths(paths);
        let active_modal = ActiveModalState::new();
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);

        let bridge = Arc::new(
            RealHostBridge::new(hub.clone(), dispatcher.clone(), popups)
                .with_active_modal(active_modal.clone())
                .with_virtual_timers(true),
        );
        let exts = Arc::new(Mutex::new(ExtensionManager::with_dirs(
            Arc::clone(&bridge) as Arc<dyn kylver_luau::HostBridge>,
            Some(bundled_extensions_dir()),
            None,
        )));
        bridge.attach_extensions(&exts);
        {
            let mut mgr = exts.lock().expect("lock mgr");
            let errs = mgr.discover_and_load();
            assert!(errs.is_empty(), "bundled extension load errors: {errs:?}");
            bridge.refresh_modal_cache_from(&mgr);
        }

        let surface =
            LuauModalSurface::new(Arc::clone(&exts), active_modal.clone(), dispatcher.clone());
        let mut snap = hub.snapshot();
        snap.theme.tokens.motion.animations_enabled = false;
        let output = kylver_shell_core::OutputInfo::new(1, "DP-1", 1280.0, 720.0, 1.0, 60_000);
        let ctx = SurfaceContext::new(
            LUAU_MODAL_SURFACE_ID,
            Arc::new(snap),
            Some(output),
            (1280.0, 720.0),
            1.0,
            true,
        );
        let mut harness = ModalLayoutHarness::new(surface, ctx, dispatcher);

        // Open Wallpaper Picker: triggers `shell.theme.backgrounds` discovery + background
        // `prefetch_thumbnails` + fallback timer for the >1 MiB wallpaper.
        harness.open_modal(&["kylver.wallpaper-picker".to_owned()]);
        harness.step(1.0 / 60.0);
        harness.settle_and_step();

        // Active card #1 (01-vivid-magenta.png) renders immediately with KIND_IMAGE + v2 ring.
        assert!(
            harness
                .runtime
                .instances()
                .iter()
                .any(|inst| inst.params[1] == KIND_IMAGE),
            "wallpaper picker must emit KIND_IMAGE instances"
        );
        assert!(
            harness.runtime.ring_layout().image_region_bytes() > 0,
            "CpuPanelRuntime must upgrade memfd ring to v2 with RGBA8 image region"
        );
        let reader = ShmRingReader::from_fd(
            harness.runtime.try_clone_ring_fd().expect("clone ring fd"),
            harness.runtime.ring_layout().total_byte_size(),
        )
        .expect("open v2 ShmRingReader");

        // Verify steady-state next frame sends zero dirty image records (stable `Pixels` handle).
        harness.runtime.mark_dirty();
        let steady_meta = harness
            .runtime
            .step_frame(1.0 / 60.0, harness.glass)
            .expect("steady step")
            .expect("steady commit");
        let steady_delta = reader
            .read_slot_image_delta(steady_meta.slot_idx as usize)
            .expect("read steady delta")
            .expect("v2 image delta header");
        assert!(
            steady_delta.updates.is_empty(),
            "steady redraw with cached wallpaper images must emit zero dirty image records"
        );

        // Rasterize frame and assert vivid magenta wallpaper pixels inside card #1!
        let small_canon = std::fs::canonicalize(&small_wp).expect("canon small");
        let small_card_key = format!(
            "luau:kylver.wallpaper-picker:wp-card:{}",
            small_canon.to_string_lossy()
        );
        let card1_rect = harness.element_rect(&small_card_key);
        let rgba1 = rasterize_modal_rgba(&harness, 1280, 720);
        let cx1 = (card1_rect[0] + card1_rect[2] * 0.5).round() as usize;
        let cy1 = (card1_rect[1] + card1_rect[3] * 0.5).round() as usize;
        let px1 = &rgba1[(cy1 * 1280 + cx1) * 4..(cy1 * 1280 + cx1) * 4 + 4];
        assert!(
            px1[0] > 180 && px1[1] < 80 && px1[2] > 150 && px1[3] > 240,
            "expected vivid magenta wallpaper pixels at center of active card #1 ({cx1}, {cy1}), got {px1:?}"
        );

        // Now navigate right to card #2 (4480x2520, > 1 MiB vivid emerald wallpaper).
        // First trigger virtual fallback timer so even before/without thumbnail completion the
        // large >4096px wallpaper displays directly, AND wait for background thumbnail generation
        // to emit `theme.thumbnail_ready` + `RequestRedraw`!
        let _ = bridge.advance_virtual_timers(700);
        let _ = harness.runtime.update_state(|host, tx_rune| {
            let right = KeyEvent {
                key: Key::Right,
                mods: rune::Mods::default(),
            };
            host.component
                .on_key(&host.ctx, &right, tx_rune, &host.dispatcher);
            true
        });
        harness.step(1.0 / 60.0);
        harness.settle_and_step();

        let large_canon = std::fs::canonicalize(&large_wp).expect("canon large");
        let large_card_key = format!(
            "luau:kylver.wallpaper-picker:wp-card:{}",
            large_canon.to_string_lossy()
        );
        let card2_rect = harness.element_rect(&large_card_key);
        let rgba2 = rasterize_modal_rgba(&harness, 1280, 720);
        let cx2 = (card2_rect[0] + card2_rect[2] * 0.5).round() as usize;
        let cy2 = (card2_rect[1] + card2_rect[3] * 0.5).round() as usize;
        let px2 = &rgba2[(cy2 * 1280 + cx2) * 4..(cy2 * 1280 + cx2) * 4 + 4];
        assert!(
            px2[0] < 90 && px2[1] > 170 && px2[2] < 100 && px2[3] > 240,
            "expected vivid emerald pixels for >1 MiB / >4096px wallpaper card #2 ({cx2}, {cy2}), got {px2:?}"
        );

        // Wait (bounded) for background thumbnail worker to cache thumbnails for BOTH wallpapers
        // and deliver `theme.thumbnail_ready` + `RequestRedraw`.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut saw_redraw = false;
        while std::time::Instant::now() < deadline {
            while let Ok(action) = rx.try_recv() {
                if action == ShellAction::RequestRedraw {
                    saw_redraw = true;
                }
            }
            let entries = hub.list_wallpapers(None, false);
            if entries.len() == 2 && entries.iter().all(|e| e.thumbnail_path.is_some()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }

        let catalog = hub.list_wallpapers(None, false);
        assert_eq!(catalog.len(), 2, "must discover both local wallpapers");
        assert!(
            catalog.iter().all(|e| e.thumbnail_path.is_some()),
            "background thumbnailer must generate cached thumbnails for both small and >4096px wallpapers: {catalog:?}"
        );
        assert!(
            saw_redraw,
            "theme.thumbnail_ready delivery must dispatch ShellAction::RequestRedraw"
        );

        // Re-step after thumbnail_ready updates entry.thumbnail_path and verify card #2 still
        // renders vivid emerald pixels from its cached JPEG thumbnail!
        harness.runtime.mark_dirty();
        harness.step(1.0 / 60.0);
        harness.settle_and_step();
        let rgba2_thumb = rasterize_modal_rgba(&harness, 1280, 720);
        let px2_thumb = &rgba2_thumb[(cy2 * 1280 + cx2) * 4..(cy2 * 1280 + cx2) * 4 + 4];
        assert!(
            px2_thumb[0] < 100 && px2_thumb[1] > 165 && px2_thumb[2] < 110 && px2_thumb[3] > 240,
            "expected vivid emerald pixels from cached thumbnail for card #2, got {px2_thumb:?}"
        );

        hub.stop();
    }

    #[test]
    fn luau_modal_empty_or_unrenderable_stays_click_through_and_hides() {
        let tmp = TempDir::new().expect("tempdir");
        let ext_dir = tmp.path().join("nil-modal");
        std::fs::create_dir_all(&ext_dir).expect("mkdir");
        std::fs::write(
            ext_dir.join("manifest.toml"),
            r#"
id = "test.nil-modal"
name = "Nil Modal"
version = "0.1.0"
kinds = ["modal"]
"#,
        )
        .expect("manifest");
        std::fs::write(
            ext_dir.join("init.luau"),
            r#"
local M = {}
function M.render_modal(_state, _ctx)
    return nil
end
return M
"#,
        )
        .expect("script");

        let mut mgr = ExtensionManager::with_dirs(
            Arc::new(NoopHostBridge),
            Some(tmp.path().to_path_buf()),
            None,
        );
        assert!(mgr.discover_and_load().is_empty());
        let exts = Arc::new(Mutex::new(mgr));
        let active_modal = ActiveModalState::new();
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);

        let hub = ServiceHub::offline();
        let snap = Arc::new(hub.snapshot());
        let hidden_ctx = SurfaceContext::new(
            LUAU_MODAL_SURFACE_ID,
            Arc::clone(&snap),
            None,
            (1440.0, 900.0),
            1.0,
            false,
        );
        let surface = LuauModalSurface::new(exts, active_modal.clone(), dispatcher.clone());
        let mut driver =
            ComponentPanelDriver::new(Box::new(surface), hidden_ctx, dispatcher.clone())
                .expect("create modal driver");

        // Hidden -> empty click-through.
        assert_eq!(driver.input_region(), Some(Vec::new()));

        // Visible with no active modal -> click-through + HidePanel.
        let visible_ctx = SurfaceContext::new(
            LUAU_MODAL_SURFACE_ID,
            Arc::clone(&snap),
            None,
            (1440.0, 900.0),
            1.0,
            true,
        );
        driver.set_visible(true);
        driver.on_context(&visible_ctx);
        let _ = driver
            .step_frame(0.0, &dispatcher)
            .expect("step empty modal");
        assert_eq!(driver.input_region(), Some(Vec::new()));
        assert_eq!(
            rx.try_recv().expect("HidePanel for empty modal"),
            ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned())
        );

        // Visible with active modal whose render_modal returns nil -> clears active_modal,
        // emits HidePanel, and stays click-through.
        active_modal.set(ActiveModal {
            ext_id: "test.nil-modal".to_owned(),
            args: json!({}),
            monitor: None,
            spec: ModalSpec::default(),
        });
        driver.on_context(&visible_ctx);
        let _ = driver
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("step nil modal");
        assert_eq!(driver.input_region(), Some(Vec::new()));
        assert!(
            !active_modal.is_open(),
            "unrenderable modal must clear active_modal"
        );
        assert_eq!(
            rx.try_recv().expect("HidePanel for nil modal"),
            ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned())
        );
    }

    #[test]
    fn luau_modal_dynamically_inherits_transparency_glass_and_live_fonts() {
        let mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
            Arc::new(kylver_luau::NoopHostBridge),
            None,
            None,
        )));
        let active_modal = ActiveModalState::new();
        let dispatcher = ShellDispatcher::noop();
        let surface = LuauModalSurface::new(mgr, active_modal, dispatcher.clone());

        let hub = kylver_services::ServiceHub::offline();
        let mut disabled_snap = hub.snapshot();
        disabled_snap.theme.tokens.transparency.surface_opacity = 1.0;
        disabled_snap.theme.tokens.transparency.raised_opacity = 1.0;
        disabled_snap.theme.tokens.transparency.frosted_glass = false;
        disabled_snap.theme.tokens.typography.sans = "IBM Plex Sans".to_owned();
        disabled_snap.theme.tokens.typography.mono = "Fira Code".to_owned();
        disabled_snap.theme.revision = 1;
        let disabled_ctx = SurfaceContext::new(
            LUAU_MODAL_SURFACE_ID,
            Arc::new(disabled_snap.clone()),
            None,
            (1440.0, 900.0),
            1.0,
            true,
        );

        let mut driver =
            ComponentPanelDriver::new(Box::new(surface), disabled_ctx, dispatcher.clone())
                .expect("mount LuauModalSurface");
        let meta_disabled = driver
            .step_frame(0.0, &dispatcher)
            .expect("step modal disabled")
            .expect("commit modal disabled");
        assert_eq!(meta_disabled.glass, PanelGlassSpec::default());

        let mut frosted_snap = disabled_snap;
        frosted_snap.theme.tokens.transparency.surface_opacity = 0.55;
        frosted_snap.theme.tokens.transparency.frosted_glass = true;
        frosted_snap.theme.tokens.transparency.backdrop_blur = 20.0;
        frosted_snap.theme.tokens.typography.sans = "Ubuntu".to_owned();
        frosted_snap.theme.tokens.typography.mono = "JetBrains Mono".to_owned();
        frosted_snap.theme.revision = 2;
        let frosted_ctx = SurfaceContext::new(
            LUAU_MODAL_SURFACE_ID,
            Arc::new(frosted_snap),
            None,
            (1440.0, 900.0),
            1.0,
            true,
        );
        driver.on_context(&frosted_ctx);
        let meta_frosted = driver
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("step modal frosted")
            .expect("commit modal frosted");
        assert_eq!(
            meta_frosted.glass,
            PanelGlassSpec {
                blur_px: 20,
                opacity_u8: 140,
            }
        );
        let (sans, mono) = driver
            .cpu_runtime()
            .runtime()
            .state
            .component
            .font_families(&frosted_ctx)
            .expect("LuauModalSurface font_families");
        assert!(sans.contains("Ubuntu"));
        assert!(mono.contains("JetBrains Mono"));
    }
}
