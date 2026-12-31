// SPDX-License-Identifier: MIT

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use kylver_kit::panel_ui::PanelStyle;
use kylver_luau::{ExtensionManager, ModalCtx, ModalSpec};
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::ServiceSlice;
use kylver_shell_core::{
    ActiveModalState, ComponentHost, KeyboardMode, LUAU_MODAL_SURFACE_ID, LogicalRect,
    PanelBlurRect, PanelRole, ShellAction, ShellComponent, ShellDispatcher, SurfaceContext,
    SurfaceLayer, SurfacePlacement, SurfaceSpec, resolve_modal_xkb_layout,
};
use rune::{Color, Cx, El, Key, KeyEvent, Tx, el};

use crate::clipboard_modal::ClipboardModalOverlay;
use crate::emoji_picker::EmojiPickerOverlay;
use crate::luau_renderer::{
    ExtensionActionSink, LuauActionSink, RenderViewCtx, ScaledImagePool, TooltipAnchorCache,
    WheelState, default_image_cache, key_event_to_json, render_view_node,
};
use crate::theme_picker::ThemePickerOverlay;
use crate::wallpaper_picker::WallpaperPickerOverlay;

pub const LUAU_MODAL_SLICES: &[ServiceSlice] = &ServiceSlice::ALL;

mod command;
mod layout;
mod native;
pub use layout::resolve_modal_rect;
use layout::{dock_bounds, frame_modal, position_modal, resolve_modal_constraints};
pub use native::resolve_native_modal;

#[derive(Clone, Debug)]
struct CachedModalContext {
    has_context: bool,
    output_name: String,
    output_size: (f32, f32),
    scale: f64,
    font_scale: f32,
    corner_radius: f32,
    card_border_width: f32,
    reduce_motion: bool,
    is_light: bool,
    caps_lock: bool,
    lid_closed: bool,
    xkb_layout: String,
    focused_window_id: Option<u64>,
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
            card_border_width: 1.0,
            reduce_motion: false,
            is_light: false,
            caps_lock: false,
            lid_closed: false,
            xkb_layout: "US".to_owned(),
            focused_window_id: None,
        }
    }
}

fn modal_xkb_layout(snap: &kylver_services::ShellSnapshot) -> String {
    resolve_modal_xkb_layout(&snap.compositor.raw().input.keyboard)
}

pub struct LuauModalSurface {
    extensions: Arc<Mutex<ExtensionManager>>,
    active_modal: ActiveModalState,
    image_pool: Arc<ScaledImagePool>,
    tooltip_anchors: Arc<TooltipAnchorCache>,
    wheel_state: WheelState,
    last_active_ext: Arc<Mutex<Option<String>>>,
    dispatcher: ShellDispatcher,
    open_generation: u64,
    last_context: Mutex<CachedModalContext>,
    has_rendered_modal: AtomicBool,
    rendered_protected: std::cell::Cell<bool>,
    hub: Option<kylver_services::ServiceHub>,
    native_theme_picker: ThemePickerOverlay,
    native_wallpaper_picker: WallpaperPickerOverlay,
    native_clipboard_modal: ClipboardModalOverlay,
    native_emoji_picker: EmojiPickerOverlay,
}

impl std::fmt::Debug for LuauModalSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LuauModalSurface")
            .field("is_open", &self.active_modal.is_open())
            .finish_non_exhaustive()
    }
}

struct KeyDispatch<'a> {
    modal: &'a kylver_shell_core::ActiveModal,
    key: &'a KeyEvent,
    dispatcher: &'a ShellDispatcher,
}

type NativeCloseCallback = Arc<dyn Fn(&str, &ShellDispatcher) + Send + Sync>;

impl LuauModalSurface {
    #[must_use]
    pub fn new(
        extensions: Arc<Mutex<ExtensionManager>>,
        active_modal: ActiveModalState,
        dispatcher: ShellDispatcher,
    ) -> Self {
        let image_pool = default_image_cache();
        let native_theme_picker =
            ThemePickerOverlay::new(None, Arc::clone(&image_pool), dispatcher.clone());
        let native_wallpaper_picker =
            WallpaperPickerOverlay::new(None, Arc::clone(&image_pool), dispatcher.clone());
        let native_clipboard_modal =
            ClipboardModalOverlay::new(None, active_modal.clone(), dispatcher.clone());
        let native_emoji_picker = EmojiPickerOverlay::new(None, dispatcher.clone());
        Self {
            extensions,
            active_modal,
            image_pool,
            tooltip_anchors: Arc::new(TooltipAnchorCache::for_panel(dispatcher.clone())),
            wheel_state: WheelState::default(),
            last_active_ext: Arc::new(Mutex::new(None)),
            dispatcher,
            open_generation: 0,
            last_context: Mutex::new(CachedModalContext::default()),
            has_rendered_modal: AtomicBool::new(false),
            rendered_protected: std::cell::Cell::new(false),
            hub: None,
            native_theme_picker,
            native_wallpaper_picker,
            native_clipboard_modal,
            native_emoji_picker,
        }
    }

    #[must_use]
    pub fn with_service_hub(mut self, hub: kylver_services::ServiceHub) -> Self {
        let on_close = self.native_close_callback();
        self.native_theme_picker = ThemePickerOverlay::new(
            Some(hub.clone()),
            Arc::clone(&self.image_pool),
            self.dispatcher.clone(),
        )
        .with_on_close(Arc::clone(&on_close));
        self.native_wallpaper_picker = WallpaperPickerOverlay::new(
            Some(hub.clone()),
            Arc::clone(&self.image_pool),
            self.dispatcher.clone(),
        )
        .with_on_close(Arc::clone(&on_close));
        self.native_clipboard_modal = ClipboardModalOverlay::new(
            Some(hub.clone()),
            self.active_modal.clone(),
            self.dispatcher.clone(),
        )
        .with_on_close(Arc::clone(&on_close));
        self.native_emoji_picker =
            EmojiPickerOverlay::new(Some(hub.clone()), self.dispatcher.clone())
                .with_on_close(on_close);
        self.hub = Some(hub);
        self
    }

    fn native_close_callback(&self) -> NativeCloseCallback {
        let active_modal = self.active_modal.clone();
        let pool = Arc::clone(&self.image_pool);
        let tooltips = Arc::clone(&self.tooltip_anchors);
        let last_ext = Arc::clone(&self.last_active_ext);
        Arc::new(move |_reason: &str, dispatcher: &ShellDispatcher| {
            let _ = active_modal.clear();
            pool.clear();
            tooltips.clear();
            *last_ext
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            dispatcher.dispatch(ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned()));
            dispatcher.dispatch(ShellAction::RequestRedraw);
        })
    }

    fn close_native_picker(&self, ext_id: &str, reason: &str) {
        native::close_native_picker(self, ext_id, reason);
    }

    fn render_native_modal(
        &self,
        modal: &kylver_shell_core::ActiveModal,
        ctx: &SurfaceContext,
        look: &kylver_kit::look::KylverLook,
    ) -> Option<El> {
        native::render_native_modal(self, modal, ctx, look)
    }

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
            self.tooltip_anchors.clear();
            self.wheel_state.clear();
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
        cached.card_border_width = look.panel_card_border_width(1.0);
        cached.reduce_motion = !look.animations;
        cached.is_light = ctx.snapshot.theme.tokens.is_light;
        cached.caps_lock = ctx.snapshot.compositor.raw().keyboard_locks.caps_lock;
        cached.lid_closed = ctx.snapshot.power.lid_closed;
        cached.xkb_layout = modal_xkb_layout(&ctx.snapshot);
        cached.focused_window_id = ctx.snapshot.compositor.raw().focused_window_id;
    }

    fn cached_context(&self) -> CachedModalContext {
        self.last_context
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn dismiss_active(&self, reason: &str, dispatcher: &ShellDispatcher) {
        if let Some(closed) = self.active_modal.clear() {
            if native::is_native_picker_id(&closed.ext_id) {
                self.close_native_picker(&closed.ext_id, reason);
            } else if let Ok(Some(h)) =
                crate::luau_renderer::try_extension_handle(&self.extensions, &closed.ext_id)
            {
                h.try_on_modal_close(reason);
            }
            self.sync_image_pool_for_modal(None);
            dispatcher.dispatch(ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned()));
            dispatcher.dispatch(ShellAction::RequestRedraw);
        } else {
            self.sync_image_pool_for_modal(None);
        }
    }

    fn close_active_on_hide_or_drop(&self, reason: &'static str) {
        let mut closed_theme_picker = false;
        if let Some(closed) = self.active_modal.clear() {
            if native::is_native_picker_id(&closed.ext_id) {
                self.close_native_picker(&closed.ext_id, reason);
                closed_theme_picker = closed.ext_id == crate::theme_picker::THEME_PICKER_MODAL_ID;
            } else if let Ok(Some(h)) =
                crate::luau_renderer::try_extension_handle(&self.extensions, &closed.ext_id)
            {
                h.try_on_modal_close(reason);
            }
        }
        if !closed_theme_picker {
            let needs_close = self
                .native_theme_picker
                .state_handle()
                .lock()
                .is_ok_and(|st| st.opened || st.preview_active);
            if needs_close {
                self.native_theme_picker.close(reason);
            }
        }
        self.sync_image_pool_for_modal(None);
    }

    fn modal_node(&self, ext_id: &str, modal_ctx: &ModalCtx) -> Option<kylver_luau::ViewNode> {
        let handle = match crate::luau_renderer::try_extension_handle(&self.extensions, ext_id) {
            Ok(handle) => handle?,
            Err(()) => {
                return Some(kylver_luau::ViewNode::stale_badge(
                    ext_id,
                    "extension manager busy",
                ));
            }
        };
        let disp = self.dispatcher.clone();
        handle.render_modal_with_timeout(
            modal_ctx,
            kylver_luau::DEFAULT_BAR_RENDER_WAIT,
            move || {
                disp.dispatch(ShellAction::RequestRedraw);
            },
        )
    }

    fn backdrop(&self, spec: &ModalSpec, look: &kylver_kit::look::KylverLook) -> El {
        let scrim_color = if spec.backdrop_dim {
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
            .motion(rune::Spring::NONE)
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(scrim_color);

        if spec.dismiss_on_outside_click {
            let modal_state = self.active_modal.clone();
            let exts = Arc::clone(&self.extensions);
            let pool = Arc::clone(&self.image_pool);
            let tooltips = Arc::clone(&self.tooltip_anchors);
            let last_ext = Arc::clone(&self.last_active_ext);
            let theme_state = self.native_theme_picker.state_handle();
            let wallpaper_state = self.native_wallpaper_picker.state_handle();
            let clipboard_state = self.native_clipboard_modal.state_handle();
            let clipboard_cache = self.native_clipboard_modal.preview_cache();
            let emoji_state = self.native_emoji_picker.state_handle();
            let hub = self.hub.clone();
            backdrop = backdrop.label("Dismiss dialog");
            backdrop = backdrop.on_press(move |host: &mut ComponentHost| {
                if let Some(closed) = modal_state.clear() {
                    let handled_native = native::dismiss_native_outside_click(
                        &native::NativeOutsideClickCtx {
                            ext_id: &closed.ext_id,
                            theme_state: &theme_state,
                            wallpaper_state: &wallpaper_state,
                            clipboard_state: &clipboard_state,
                            clipboard_cache: &clipboard_cache,
                            emoji_state: &emoji_state,
                            hub: hub.as_ref(),
                        },
                        host,
                    );
                    if !handled_native
                        && let Ok(Some(h)) =
                            crate::luau_renderer::try_extension_handle(&exts, &closed.ext_id)
                    {
                        h.try_on_modal_close("outside_click");
                    }
                    pool.clear();
                    tooltips.clear();
                    *last_ext
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                    host.dispatch(ShellAction::HidePanel(LUAU_MODAL_SURFACE_ID.to_owned()));
                    host.dispatch(ShellAction::RequestRedraw);
                }
            });
        }
        backdrop
    }

    fn dispatch_escape_dismiss(
        &self,
        modal: &kylver_shell_core::ActiveModal,
        key: &KeyEvent,
        dispatcher: &ShellDispatcher,
    ) -> bool {
        if key.key == Key::Escape && modal.spec.dismiss_on_escape {
            self.dismiss_active("escape", dispatcher);
            return true;
        }
        false
    }

    fn dispatch_luau_key(&self, req: KeyDispatch<'_>, tx: &mut Tx) -> bool {
        let (handled, reveal) = crate::luau_renderer::try_extension_handle_for_input(
            &self.extensions,
            &req.modal.ext_id,
        )
        .ok()
        .flatten()
        .map_or((false, None), |h| {
            h.try_on_modal_key_with_reveal(key_event_to_json(req.key))
        });
        let after_key_modal = self.active_modal.get();
        self.sync_image_pool_for_modal(after_key_modal.as_ref().map(|m| m.ext_id.as_str()));
        if !handled {
            return self.dispatch_escape_dismiss(req.modal, req.key, req.dispatcher);
        }
        if let Some(target) = reveal {
            tx.scroll_into_view(format!("luau:{}:{}", req.modal.ext_id, target));
        }
        req.dispatcher.dispatch(ShellAction::RequestRedraw);
        true
    }

    fn has_rendered_active_modal(&self) -> bool {
        self.active_modal.is_open() && self.has_rendered_modal.load(Ordering::Acquire)
    }
}

impl ShellComponent for LuauModalSurface {
    fn is_protected(&self) -> bool {
        self.rendered_protected.get() || self.active_modal.is_protected()
    }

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
        self.rendered_protected.set(false);
        self.has_rendered_modal.store(false, Ordering::Release);
        self.close_active_on_hide_or_drop("hide");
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
            "open" | "show" | "toggle" => self.open_command(action, args, dispatcher),
            other => Err(format!("unsupported luau-modal command `{other}`")),
        }
    }

    fn on_key(
        &mut self,
        ctx: &SurfaceContext,
        key: &KeyEvent,
        tx: &mut Tx,
        dispatcher: &ShellDispatcher,
    ) -> bool {
        self.record_context(ctx);
        let Some(modal) = self.active_modal.get() else {
            self.sync_image_pool_for_modal(None);
            return false;
        };
        self.sync_image_pool_for_modal(Some(&modal.ext_id));

        if let Some(handled) = native::handle_native_key(self, &modal.ext_id, key, tx) {
            if handled {
                dispatcher.dispatch(ShellAction::RequestRedraw);
                return true;
            }
            return self.dispatch_escape_dismiss(&modal, key, dispatcher);
        }
        self.dispatch_luau_key(
            KeyDispatch {
                modal: &modal,
                key,
                dispatcher,
            },
            tx,
        )
    }

    fn view(&self, ctx: &SurfaceContext, _cx: &mut Cx<ComponentHost>) -> El {
        self.record_context(ctx);
        let active = self.active_modal.get();
        // The service may cancel or replace this modal between rendering and commit.
        self.rendered_protected.set(
            active
                .as_ref()
                .is_some_and(kylver_shell_core::ActiveModal::is_protected),
        );
        let Some(modal) = active else {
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
            card_border_width: look.panel_card_border_width(1.0),
            reduce_motion: !look.animations,
            is_light: ctx.snapshot.theme.tokens.is_light,
            emoji_font: kylver_kit::fonts::has_emoji_font(),
            caps_lock: ctx.snapshot.compositor.raw().keyboard_locks.caps_lock,
            lid_closed: ctx.snapshot.power.lid_closed,
            xkb_layout: modal_xkb_layout(&ctx.snapshot),
            args: modal.args.clone(),
            open_generation: self.open_generation,
        };

        let action_sink: Arc<dyn LuauActionSink> = Arc::new(ExtensionActionSink::new(
            Arc::clone(&self.extensions),
            self.dispatcher.clone(),
        ));
        let mut render_ctx = RenderViewCtx::panel(&look, modal.ext_id.clone(), action_sink)
            .with_image_pool(Arc::clone(&self.image_pool))
            .with_tooltip_anchors(Arc::clone(&self.tooltip_anchors))
            .with_panel_style(panel_style);
        render_ctx.wheel_state = Some(&self.wheel_state);

        let body = if let Some(native_body) = self.render_native_modal(&modal, ctx, &look) {
            Some(native_body)
        } else {
            self.modal_node(&modal.ext_id, &modal_ctx)
                .map(|node| render_view_node(&node, &render_ctx))
        };

        let Some(body) = body else {
            self.has_rendered_modal.store(false, Ordering::Release);
            if ctx.visible {
                self.dismiss_active("render_empty", &self.dispatcher);
            }
            return el().key("luau-modal-empty").w_full().h_full();
        };
        self.has_rendered_modal.store(true, Ordering::Release);

        let (dock_margin, constraints) = dock_bounds(modal.spec.placement, constraints);
        self.wheel_state.finish_frame();
        let framed = frame_modal(&modal, constraints, &render_ctx, body);
        let backdrop = self.backdrop(&modal.spec, &look);
        position_modal(&modal, dock_margin, framed, backdrop)
    }

    fn has_custom_input_region(&self) -> bool {
        true
    }

    fn input_region(
        &self,
        ctx: &SurfaceContext,
        elements: &[rune::ElementInfo],
    ) -> Option<Vec<LogicalRect>> {
        if !ctx.visible || !self.has_rendered_active_modal() {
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

    fn has_custom_blur_rect(&self) -> bool {
        true
    }

    fn blur_rect(
        &self,
        ctx: &SurfaceContext,
        elements: &[rune::ElementInfo],
    ) -> Option<PanelBlurRect> {
        if !ctx.visible || !self.has_rendered_active_modal() {
            return None;
        }
        let modal = self.active_modal.get()?;
        if modal.spec.placement == kylver_luau::ModalPlacement::Fullscreen {
            return None;
        }
        let look = crate::look_from_snapshot(&ctx.snapshot);
        let style = PanelStyle::from_look(&look);
        let radius = look.panel_corner_radius(style.corner_radius);
        crate::blur_rect_from_element(elements, |key| key.starts_with("luau-modal-card:"), radius)
    }
}

impl Drop for LuauModalSurface {
    fn drop(&mut self) {
        self.close_active_on_hide_or_drop("close");
    }
}

#[cfg(test)]
mod layout_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod picker_fixture {
    use serde_json::json;

    #[derive(Default)]
    pub(super) struct PickerMockBridge {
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

    impl PickerMockBridge {
        pub(super) fn populated() -> Self {
            Self {
                wallpapers: sample_wallpapers(),
                themes: sample_themes(),
            }
        }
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
}
