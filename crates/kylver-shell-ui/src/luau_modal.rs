//! Standalone Luau modal overlay surface ([`LuauModalSurface`]) with [`KeyboardMode::Exclusive`],
//! dimmed backdrop scrim, outside-click and Escape dismissal, [`ModalPlacement`] geometry, and
//! [`ModalChrome`] framing.

use std::sync::{Arc, Mutex};

use kylver_kit::panel_ui::{PanelStyle, panel_card_frame_with_effects};
use kylver_luau::{ExtensionManager, ModalChrome, ModalCtx, ModalPlacement, ModalSpec};
use kylver_services::ServiceSlice;
use kylver_shell_core::{
    ActiveModal, ActiveModalState, ComponentHost, KeyboardMode, LUAU_MODAL_SURFACE_ID, LogicalRect,
    PanelRole, ShellAction, ShellComponent, ShellDispatcher, SurfaceContext, SurfaceLayer,
    SurfacePlacement, SurfaceSpec,
};
use rune::{Color, Cx, El, Key, KeyEvent, Tx, el};

use crate::luau_renderer::{
    ExtensionActionSink, LuauActionSink, RenderViewCtx, ScaledImagePool, default_image_cache,
    key_event_to_json, render_view_node,
};

/// Slices subscribed to by [`LuauModalSurface`].
pub const LUAU_MODAL_SLICES: &[ServiceSlice] = &ServiceSlice::ALL;

/// Computes the output-local modal frame rectangle for `spec` on `output_size`.
#[must_use]
pub fn resolve_modal_rect(spec: &ModalSpec, output_size: (f32, f32)) -> LogicalRect {
    let mon_w = if output_size.0.is_finite() {
        output_size.0.max(320.0)
    } else {
        1920.0
    };
    let mon_h = if output_size.1.is_finite() {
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
    let max_w = (mon_w * max_w_frac).max(240.0);
    let max_h = (mon_h * max_h_frac).max(160.0);
    let clamp_dim = |val: Option<f32>, default: f32, lo: f32, hi: f32| -> f32 {
        val.filter(|v| v.is_finite())
            .unwrap_or(default)
            .clamp(lo, hi)
    };

    match spec.placement {
        ModalPlacement::Fullscreen => LogicalRect {
            x: 0.0,
            y: 0.0,
            width: mon_w,
            height: mon_h,
        },
        ModalPlacement::Center => {
            let w = clamp_dim(spec.width, 560.0, 240.0, max_w);
            let h = clamp_dim(spec.height, 420.0, 160.0, max_h);
            LogicalRect {
                x: ((mon_w - w) * 0.5).max(0.0),
                y: ((mon_h - h) * 0.5).max(0.0),
                width: w,
                height: h,
            }
        }
        ModalPlacement::TopDock => {
            let w = clamp_dim(spec.width, 620.0, 240.0, max_w);
            let h = clamp_dim(spec.height, 360.0, 160.0, max_h);
            LogicalRect {
                x: ((mon_w - w) * 0.5).max(0.0),
                y: 44.0_f32.min((mon_h - h).max(0.0)),
                width: w,
                height: h,
            }
        }
        ModalPlacement::BottomDock => {
            let w = clamp_dim(spec.width, 620.0, 240.0, max_w);
            let h = clamp_dim(spec.height, 320.0, 160.0, max_h);
            LogicalRect {
                x: ((mon_w - w) * 0.5).max(0.0),
                y: (mon_h - h - 24.0).max(0.0),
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

    fn on_show(&mut self) {
        self.open_generation = self.open_generation.saturating_add(1);
    }

    fn on_hide(&mut self) {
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
            self.sync_image_pool_for_modal(None);
            return el().w_full().h_full();
        };
        self.sync_image_pool_for_modal(Some(&modal.ext_id));

        let look = crate::look_from_snapshot(&ctx.snapshot);
        let panel_style = PanelStyle::from_look(&look);
        let output_size = ctx.output_size();
        let rect = resolve_modal_rect(&modal.spec, output_size);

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
            return el().w_full().h_full();
        };

        let action_sink: Arc<dyn LuauActionSink> = Arc::new(ExtensionActionSink::new(
            Arc::clone(&self.extensions),
            self.dispatcher.clone(),
        ));
        let render_ctx = RenderViewCtx::panel(&look, modal.ext_id.clone(), action_sink)
            .with_image_pool(Arc::clone(&self.image_pool))
            .with_panel_style(panel_style);

        let body = render_view_node(&view_node, &render_ctx);
        let framed = match modal.spec.chrome {
            ModalChrome::Card => panel_card_frame_with_effects(
                &format!("luau-modal-card:{}", modal.ext_id),
                &modal.ext_id,
                rect.width,
                panel_style.corner_radius,
                1.0,
                &look,
                Some(&look.effects),
                [body],
            )
            .on_background_press(|_host: &mut ComponentHost| {}),
            ModalChrome::Frameless => el()
                .key(format!("luau-modal-frameless:{}", modal.ext_id))
                .w(rect.width)
                .max_h(rect.height)
                .on_background_press(|_host: &mut ComponentHost| {})
                .child(body),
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
            .w_full()
            .h_full()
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

        el().key("luau-modal-root")
            .w_full()
            .h_full()
            .child(backdrop)
            .child(
                el().key(format!("luau-modal-pos:{}", modal.ext_id))
                    .absolute(rect.x, rect.y)
                    .child(framed),
            )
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
}
