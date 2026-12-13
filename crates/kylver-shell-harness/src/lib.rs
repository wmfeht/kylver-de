//! Headless Rune test and visual development harness for Kylver's status bar, built-in shell
//! overlays, and bundled Luau widgets.
//!
//! Mounts a composite [`ShellHarnessComponent`] inside [`rune::App<ComponentHost>`] so the exact
//! production [`kylver_shell_ui`] surfaces and [`kylver_luau::ExtensionManager`] run without a
//! Wayland compositor or display server. Supports Rune's built-in headless CLI tooling (`--snap`,
//! `--tree`, `--script`, `--crop`, `--strip`, `--video`, `--trace`, `--settle`, `--scene`) as well
//! as fast CPU-only in-process integration tests via [`HeadlessHarness`].

pub mod action_loop;
pub mod fixtures;
pub mod scenes;

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use anyhow::{Context, Result};
use image::{ImageFormat, Rgba, RgbaImage};
use kylver_kit::fonts::shell_fonts;
use kylver_kit::look::KylverLook;
use kylver_luau::{ExtensionManager, HostBridge};
use kylver_services::{BarBackgroundMode, ServiceHub, ShellConfig};
use kylver_shell_core::{
    ActiveModalState, BarAnchorRegistry, BarEdge, ComponentHost, DEFAULT_OUTPUT_HEIGHT,
    DEFAULT_OUTPUT_WIDTH, ExtensionEventGuard, LogicalRect, NotchSpec, OutputInfo, PanelRole,
    PopupCoordinator, RealHostBridge, ShellAction, ShellComponent, ShellDispatcher, SurfaceContext,
    SurfaceLayer, SurfacePlacement, SurfaceSpec, compute_bar_bleed_insets,
    discover_bundled_extensions_dir, discover_user_extensions_dir,
    wire_service_events_to_extensions,
};
use kylver_shell_ui::{
    CaptureHudSurface, LuauBarExtensions, LuauHudSurface, LuauModalSurface, LuauPanelSurface,
    LuauStatusBar, NotificationToastSurface, StartMenu, StatusBar,
    notification_toasts_should_be_visible,
};
use rune::{
    App, AppSpec, Color, Cx, El, Env, FontSmoothing, Key, KeyEvent, Mods, Pixels, Runtime,
    SurfaceFit, TextStyle, Tx, el, text,
};
use serde_json::{Value, json};
use tracing::warn;

use crate::action_loop::{HarnessActionLoop, PanelOpenGeometry};
use crate::fixtures::{FixtureProfile, apply_fixture, build_compositor_snapshot};
use crate::scenes::SCENES;

/// Runtime mode for the shell harness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HarnessMode {
    /// Completely isolated offline mode backed by deterministic [`FixtureProfile`] data.
    Offline(FixtureProfile),
    /// Opt-in live session mode backed by real D-Bus / XDG / session services.
    Live,
}

impl Default for HarnessMode {
    fn default() -> Self {
        Self::Offline(FixtureProfile::Rich)
    }
}

/// Which bar implementation to mount in Layer 1.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BarMode {
    /// Production built-in 5-zone [`StatusBar`] with Luau right-zone indicators.
    #[default]
    StatusBar,
    /// Standalone 5-zone [`LuauStatusBar`] composing Luau bar extensions across all zones.
    LuauStatusBar,
}

/// Configuration for building a headless Kylver shell harness [`App`] or [`HeadlessHarness`].
#[derive(Clone, Debug)]
pub struct HarnessConfig {
    /// Offline fixture profile (default) or opt-in live session services.
    pub mode: HarnessMode,
    /// Built-in [`StatusBar`] with Luau right indicators vs. standalone [`LuauStatusBar`].
    pub bar_mode: BarMode,
    /// Initial logical viewport `(width, height)` in points.
    pub viewport_size: (f32, f32),
    /// Initial display scale factor.
    pub scale: f32,
    /// Optional status bar edge override (`top`, `bottom`, `left`, `right`).
    pub edge: Option<BarEdge>,
    /// Optional floating bar override.
    pub floating: Option<bool>,
    /// Optional bar background mode override (`opaque`, `glassy`, `transparent`).
    pub bar_background: Option<BarBackgroundMode>,
    /// Optional bar height scale multiplier (`0.5..=2.0`).
    pub bar_height_scale: Option<f32>,
    /// Optional synthetic top display notch `(width, height)`.
    pub notch: Option<(f32, f32)>,
    /// Optional Kylver theme preset name (e.g. `"default"`).
    pub theme_preset: Option<String>,
    /// Optional explicit directory containing bundled Luau extensions.
    pub extensions_dir: Option<PathBuf>,
    /// Optional allowlist of extension IDs to keep active (others unloaded).
    pub only_extensions: Option<Vec<String>>,
    /// Disable Luau extensions completely and render only built-in Rust chrome.
    pub no_extensions: bool,
    /// Extension ID whose anchored popup panel should be opened after initial anchor layout.
    pub open_panel: Option<String>,
    /// Modal extension ID or command alias to open on startup.
    pub open_modal: Option<String>,
    /// Synthetic extension events `(topic, json_payload)` delivered at startup.
    pub trigger_events: Vec<(String, Value)>,
    /// Open the built-in Start Menu launcher on startup.
    pub show_launcher: bool,
    /// Enable live notification toast rendering on startup.
    pub show_toasts: bool,
    /// Enable the active-recording border HUD on startup.
    pub show_capture_hud: bool,
    /// Optional wallpaper image path rendered behind the shell chrome.
    pub wallpaper_path: Option<PathBuf>,
    /// Skip host fontconfig Nerd Font discovery and use Rune's embedded fonts only.
    pub embedded_fonts: bool,
    /// Register `rune::tooling::set_tree_hook` to attach Kylver telemetry to `--tree` JSON.
    pub install_tree_hook: bool,
}

impl Default for HarnessConfig {
    fn default() -> Self {
        Self {
            mode: HarnessMode::Offline(FixtureProfile::Rich),
            bar_mode: BarMode::StatusBar,
            viewport_size: (DEFAULT_OUTPUT_WIDTH, DEFAULT_OUTPUT_HEIGHT),
            scale: 1.0,
            edge: None,
            floating: None,
            bar_background: None,
            bar_height_scale: None,
            notch: None,
            theme_preset: None,
            extensions_dir: None,
            only_extensions: None,
            no_extensions: false,
            open_panel: None,
            open_modal: None,
            trigger_events: Vec::new(),
            show_launcher: false,
            show_toasts: false,
            show_capture_hud: false,
            wallpaper_path: None,
            embedded_fonts: false,
            install_tree_hook: true,
        }
    }
}

/// Composite [`ShellComponent`] mounting the Kylver bar, anchored Luau popups, modals, HUD/OSD,
/// notification toasts, capture HUD, and Start Menu inside a single Rune [`ComponentHost`].
pub struct ShellHarnessComponent {
    hub: ServiceHub,
    config: HarnessConfig,
    bar_mode: BarMode,
    status_bar: StatusBar,
    luau_status_bar: Option<LuauStatusBar>,
    luau_panel: Option<LuauPanelSurface>,
    luau_modal: Option<LuauModalSurface>,
    luau_hud: Option<LuauHudSurface>,
    toasts: NotificationToastSurface,
    capture_hud: CaptureHudSurface,
    start_menu: StartMenu,
    extensions: Option<Arc<Mutex<ExtensionManager>>>,
    bridge: Option<Arc<RealHostBridge>>,
    bar_anchors: Arc<BarAnchorRegistry>,
    popups: Arc<Mutex<PopupCoordinator>>,
    active_modal: ActiveModalState,
    action_loop: HarnessActionLoop,
    telemetry: Arc<Mutex<Value>>,
    loaded_extensions: Vec<String>,
    extension_load_errors: Vec<String>,
    pending_open_panel: Option<String>,
    pending_open_panel_delay_frames: u8,
    last_seen_revision: u64,
    wallpaper_pixels: Option<Pixels>,
    _ext_event_guard: Option<ExtensionEventGuard>,
}

/// Shared live handles read by `rune::tooling::set_tree_hook` so `--tree` always reflects
/// post-layout `on_layout` anchors even after zero-`dt` `--settle` passes.
struct LiveTreeState {
    hub: ServiceHub,
    bar_anchors: Arc<BarAnchorRegistry>,
    popups: Arc<Mutex<PopupCoordinator>>,
    active_modal: ActiveModalState,
    telemetry: Arc<Mutex<Value>>,
}

impl LiveTreeState {
    fn snapshot_json(&self) -> Value {
        let mut base = self
            .telemetry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Value::Object(ref mut map) = base {
            let snap = self.hub.snapshot();
            let mut anchors_map = serde_json::Map::new();
            for anchor in self.bar_anchors.anchors_for_monitor(Some("DP-1"), Some(1)) {
                anchors_map.insert(
                    anchor.owner_id,
                    json!({
                        "x": anchor.rect.x,
                        "y": anchor.rect.y,
                        "width": anchor.rect.width,
                        "height": anchor.rect.height,
                        "section": format!("{:?}", anchor.section),
                    }),
                );
            }
            let active_popout = self
                .popups
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .active_popout_owner()
                .map(str::to_owned);
            let active_modal = self.active_modal.get().map(|m| m.ext_id);

            map.insert("theme_preset".to_owned(), json!(snap.theme.active_preset));
            map.insert("bar_anchors".to_owned(), Value::Object(anchors_map));
            map.insert("active_popout".to_owned(), json!(active_popout));
            map.insert("active_modal".to_owned(), json!(active_modal));
            map.insert(
                "active_workspace".to_owned(),
                json!(snap.compositor.active_workspace_id()),
            );
            map.insert(
                "active_layout".to_owned(),
                json!(snap.compositor.active_layout()),
            );
        }
        base
    }
}

impl ShellHarnessComponent {
    /// Builds a ready-to-mount [`ComponentHost`] and shared telemetry handle from `config`.
    ///
    /// # Errors
    /// Returns an error if an explicitly requested wallpaper image fails to load.
    pub fn build_host(config: HarnessConfig) -> Result<(ComponentHost, Arc<Mutex<Value>>)> {
        let is_live = matches!(config.mode, HarnessMode::Live);
        let hub = if is_live {
            let live_hub = ServiceHub::new();
            live_hub.start_background_watchers();
            live_hub.start_session_services();
            live_hub
        } else {
            ServiceHub::offline()
        };
        let (host, live) = build_host_with_hub(config, hub)?;
        Ok((host, live.telemetry))
    }

    fn current_bar_geometry(&self, ctx: &SurfaceContext) -> (LogicalRect, BarEdge, f32, bool) {
        let look = KylverLook::from_tokens(&ctx.snapshot.theme.tokens);
        let bar_cfg = &ctx.snapshot.config.bar;
        let edge = bar_cfg.position;
        let floating = bar_cfg.floating;
        let thickness =
            (ctx.snapshot.theme.tokens.space.bar_height * bar_cfg.bar_height_scale).max(24.0);
        let output_size = ctx.output_size();
        let bar_fx = look.effects.for_bar();
        let bleed = compute_bar_bleed_insets(
            edge,
            output_size,
            floating.then_some((10.0, 6.0)),
            bar_fx.max_bleed_px(),
        );
        let base_rect = SurfacePlacement::Bar {
            edge,
            thickness,
            floating_margin_x: 10.0,
            floating_margin_y: 6.0,
        }
        .resolve_rect(output_size, floating);

        let expanded = match edge {
            BarEdge::Top => LogicalRect {
                x: (base_rect.x - bleed.side).max(0.0),
                y: (base_rect.y - bleed.outer).max(0.0),
                width: (base_rect.width + 2.0 * bleed.side).min(output_size.0),
                height: (base_rect.height + bleed.outer + bleed.inward).min(output_size.1),
            },
            BarEdge::Bottom => LogicalRect {
                x: (base_rect.x - bleed.side).max(0.0),
                y: (base_rect.y - bleed.inward).max(0.0),
                width: (base_rect.width + 2.0 * bleed.side).min(output_size.0),
                height: (base_rect.height + bleed.outer + bleed.inward).min(output_size.1),
            },
            BarEdge::Left => LogicalRect {
                x: (base_rect.x - bleed.outer).max(0.0),
                y: (base_rect.y - bleed.side).max(0.0),
                width: (base_rect.width + bleed.outer + bleed.inward).min(output_size.0),
                height: (base_rect.height + 2.0 * bleed.side).min(output_size.1),
            },
            BarEdge::Right => LogicalRect {
                x: (base_rect.x - bleed.inward).max(0.0),
                y: (base_rect.y - bleed.side).max(0.0),
                width: (base_rect.width + bleed.outer + bleed.inward).min(output_size.0),
                height: (base_rect.height + 2.0 * bleed.side).min(output_size.1),
            },
        };
        (expanded, edge, thickness, floating)
    }

    fn apply_scene(&mut self, scene_name: &str) {
        let mut cfg = self.hub.snapshot().config;
        // Reset overlays so each scene starts clean.
        let _ = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .dismiss();
        let _ = self.active_modal.clear();
        self.action_loop.panel_visible = false;
        self.action_loop.modal_visible = false;
        self.action_loop.launcher_visible = false;
        self.action_loop.toasts_visible = false;
        self.action_loop.capture_hud_visible = false;
        self.pending_open_panel = None;
        self.bar_mode = self.config.bar_mode;

        match scene_name {
            "bar" => {
                cfg.bar.position = BarEdge::Top;
                cfg.bar.floating = false;
                self.hub.set_config(cfg);
            }
            "bar-floating" => {
                cfg.bar.position = BarEdge::Top;
                cfg.bar.floating = true;
                self.hub.set_config(cfg);
            }
            "bar-bottom" => {
                cfg.bar.position = BarEdge::Bottom;
                cfg.bar.floating = false;
                self.hub.set_config(cfg);
            }
            "bar-left" => {
                cfg.bar.position = BarEdge::Left;
                cfg.bar.floating = false;
                self.hub.set_config(cfg);
            }
            "bar-right" => {
                cfg.bar.position = BarEdge::Right;
                cfg.bar.floating = false;
                self.hub.set_config(cfg);
            }
            "bar-notch" => {
                cfg.bar.position = BarEdge::Top;
                cfg.bar.floating = false;
                self.hub.set_config(cfg);
                let mut bar = StatusBar::new().with_notch(Some(NotchSpec {
                    connector: "DP-1".to_owned(),
                    width: 220.0,
                    height: 32.0,
                    edge: BarEdge::Top,
                    notch_floor: None,
                }));
                if let Some(ext_mgr) = self.extensions.as_ref() {
                    let composer = LuauBarExtensions::new(
                        Arc::clone(ext_mgr),
                        Arc::clone(&self.bar_anchors),
                        ShellDispatcher::noop(),
                    );
                    bar = bar.with_right_indicators(
                        composer.right_indicators_hook_for::<ComponentHost>(),
                    );
                }
                self.status_bar = bar;
            }
            "bar-luau-full" => {
                cfg.bar.position = BarEdge::Top;
                cfg.bar.floating = false;
                self.hub.set_config(cfg);
                self.bar_mode = BarMode::LuauStatusBar;
            }
            "panel-audio" => self.queue_open_panel("kylver.audio"),
            "panel-network" => self.queue_open_panel("kylver.network"),
            "panel-power" => self.queue_open_panel("kylver.power"),
            "panel-notifications" => self.queue_open_panel("kylver.notifications"),
            "panel-tray" => self.queue_open_panel("kylver.tray"),
            "panel-capture" => self.queue_open_panel("kylver.capture"),
            "panel-monitor" => self.queue_open_panel("kylver.monitor"),
            "panel-bluetooth" => self.queue_open_panel("kylver.bluetooth"),
            "panel-media" => self.queue_open_panel("kylver.media"),
            "panel-clock" => self.queue_open_panel("kylver.clock"),
            "panel-keyboard-layout" => self.queue_open_panel("kylver.keyboard-layout"),
            "modal-wallpaper" => {
                let _ = self.action_loop.open_extension_modal(
                    "kylver.wallpaper-picker",
                    self.extensions.as_ref(),
                    &self.active_modal,
                    &self.popups,
                );
            }
            "modal-clipboard" => {
                let _ = self.action_loop.open_extension_modal(
                    "kylver.clipboard",
                    self.extensions.as_ref(),
                    &self.active_modal,
                    &self.popups,
                );
            }
            "modal-theme-picker" => {
                let _ = self.action_loop.open_extension_modal(
                    "kylver.theme-picker",
                    self.extensions.as_ref(),
                    &self.active_modal,
                    &self.popups,
                );
            }
            "modal-emojis" => {
                let _ = self.action_loop.open_extension_modal(
                    "kylver.emojis",
                    self.extensions.as_ref(),
                    &self.active_modal,
                    &self.popups,
                );
            }
            "hud-osd" => {
                if let Some(ext_mgr) = self.extensions.as_ref() {
                    let mut mgr = ext_mgr
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let _ = mgr.deliver_event(
                        "osd.volume",
                        json!({ "percent": 72, "muted": false, "label": "Volume" }),
                    );
                }
            }
            "toasts" => {
                self.action_loop.toasts_visible = true;
            }
            "launcher" => {
                self.action_loop.launcher_visible = true;
                self.start_menu.on_show();
            }
            "recording" => {
                if !matches!(self.config.mode, HarnessMode::Live) {
                    apply_fixture(
                        &self.hub,
                        FixtureProfile::Recording,
                        self.config.viewport_size,
                        self.config.scale,
                    );
                    self.action_loop
                        .set_compositor_state(build_compositor_snapshot(
                            FixtureProfile::Recording,
                            self.config.viewport_size,
                            self.config.scale,
                        ));
                }
                self.action_loop.capture_hud_visible = true;
            }
            _ => {}
        }
        self.refresh_telemetry();
    }

    fn queue_open_panel(&mut self, ext_id: &str) {
        self.pending_open_panel = Some(ext_id.to_owned());
        self.pending_open_panel_delay_frames = 1;
    }

    fn poll_tick(&mut self, t_secs: f64, dispatcher: &ShellDispatcher) -> bool {
        let mut changed = false;

        if let Some(bridge) = self.bridge.as_ref() {
            let elapsed_ms = if t_secs.is_finite() && t_secs > 0.0 {
                (t_secs * 1000.0).round() as u64
            } else {
                0
            };
            if bridge.advance_virtual_timers(elapsed_ms) > 0 {
                changed = true;
            }
        }

        if self.action_loop.drain(
            &self.hub,
            self.extensions.as_ref(),
            &self.popups,
            &self.active_modal,
            dispatcher,
        ) {
            changed = true;
        }

        if let Some(ext_id) = self.pending_open_panel.clone() {
            if self.pending_open_panel_delay_frames > 0 {
                self.pending_open_panel_delay_frames -= 1;
                changed = true;
            } else {
                self.pending_open_panel = None;
                let snap = self.hub.snapshot();
                let edge = snap.config.bar.position;
                let floating = snap.config.bar.floating;
                let thickness = (snap.theme.tokens.space.bar_height
                    * snap.config.bar.bar_height_scale)
                    .max(24.0);
                self.action_loop.open_extension_panel(
                    &ext_id,
                    PanelOpenGeometry {
                        output_size: self.config.viewport_size,
                        bar_edge: edge,
                        bar_thickness: thickness,
                        floating,
                    },
                    &self.bar_anchors,
                    &self.popups,
                );
                changed = true;
            }
        }

        if !matches!(self.config.mode, HarnessMode::Live) {
            self.hub.sync_service_snapshots();
        }
        let latest_rev = self.hub.snapshot().revision;
        if latest_rev != self.last_seen_revision {
            self.last_seen_revision = latest_rev;
            changed = true;
        }

        self.refresh_telemetry();
        changed
    }

    fn effective_context(&self, base: &SurfaceContext) -> SurfaceContext {
        let mut ctx = base.clone();
        ctx.snapshot = Arc::new(self.hub.snapshot());
        ctx.active_popout_owner = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_popout_owner()
            .map(str::to_owned)
            .or_else(|| {
                self.action_loop
                    .launcher_visible
                    .then(|| "launcher".to_owned())
            });
        ctx.logical_size = self.config.viewport_size;
        ctx.scale = self.config.scale;
        ctx
    }

    fn refresh_telemetry(&self) {
        let snap = self.hub.snapshot();
        let mut anchors_map = serde_json::Map::new();
        for anchor in self.bar_anchors.anchors_for_monitor(Some("DP-1"), Some(1)) {
            anchors_map.insert(
                anchor.owner_id,
                json!({
                    "x": anchor.rect.x,
                    "y": anchor.rect.y,
                    "width": anchor.rect.width,
                    "height": anchor.rect.height,
                    "section": format!("{:?}", anchor.section),
                }),
            );
        }
        let active_popout = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_popout_owner()
            .map(str::to_owned);
        let active_modal = self.active_modal.get().map(|m| m.ext_id);

        let payload = json!({
            "mode": match self.config.mode {
                HarnessMode::Offline(_) => "offline",
                HarnessMode::Live => "live",
            },
            "fixture": match self.config.mode {
                HarnessMode::Offline(profile) => Value::String(profile.as_str().to_owned()),
                HarnessMode::Live => Value::Null,
            },
            "bar_mode": match self.bar_mode {
                BarMode::StatusBar => "status-bar",
                BarMode::LuauStatusBar => "luau-status-bar",
            },
            "theme_preset": snap.theme.active_preset,
            "loaded_extensions": self.loaded_extensions,
            "extension_load_errors": self.extension_load_errors,
            "bar_anchors": anchors_map,
            "active_popout": active_popout,
            "active_modal": active_modal,
            "active_workspace": snap.compositor.active_workspace_id(),
            "active_layout": snap.compositor.active_layout(),
            "launcher_visible": self.action_loop.launcher_visible,
            "toasts_visible": self.action_loop.toasts_visible,
            "capture_hud_visible": self.action_loop.capture_hud_visible,
            "dispatched_actions": self.action_loop.recorded_actions_json(),
        });

        *self
            .telemetry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = payload;
    }

    fn backdrop_view(&self, look: &KylverLook) -> El {
        let base_color = Color {
            r: (look.bg_base.r * 0.65).clamp(0.0, 1.0),
            g: (look.bg_base.g * 0.70).clamp(0.0, 1.0),
            b: (look.bg_base.b * 0.85).clamp(0.0, 1.0),
            a: 1.0,
        };
        let base = el()
            .key("harness-backdrop")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .fill(base_color);

        if let Some(pixels) = self.wallpaper_pixels.as_ref() {
            return base.child(
                el().key("harness-wallpaper")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .pixels_fit(pixels, SurfaceFit::Fill),
            );
        }

        base
    }

    fn tooltip_view(&self, look: &KylverLook) -> Option<El> {
        let (_owner, label) = self.action_loop.active_tooltip.as_ref()?;
        Some(
            el().key("harness-tooltip")
                .absolute(16.0, 40.0)
                .px(8.0)
                .py(4.0)
                .radius(look.round(6.0))
                .fill(look.bg_overlay)
                .border(1.0, look.border_base)
                .child(
                    text(label.clone())
                        .font(TextStyle::new(11.0, 500.0))
                        .color(look.text_strong),
                ),
        )
    }
}

impl ShellComponent for ShellHarnessComponent {
    fn spec(&self) -> SurfaceSpec {
        SurfaceSpec {
            panel_id: "shell-harness".to_owned(),
            role: PanelRole::Hud,
            layer: SurfaceLayer::Overlay,
            placement: SurfacePlacement::FullScreen,
            exclusive_zone: None,
            keyboard_mode: kylver_shell_core::KeyboardMode::OnDemand,
            initially_visible: true,
            glass_blur_px: 0,
            glass_opacity_u8: 255,
        }
    }

    fn view(&self, ctx: &SurfaceContext, cx: &mut Cx<ComponentHost>) -> El {
        let live_ctx = self.effective_context(ctx);
        let ctx = &live_ctx;
        let look = KylverLook::from_tokens(&ctx.snapshot.theme.tokens);
        let (bar_rect, _edge, _thickness, _floating) = self.current_bar_geometry(ctx);

        let mut bar_ctx = ctx.clone();
        bar_ctx.logical_size = (bar_rect.width, bar_rect.height);

        let bar_content = match self.bar_mode {
            BarMode::StatusBar => self.status_bar.view(&bar_ctx, cx),
            BarMode::LuauStatusBar => {
                if let Some(bar) = self.luau_status_bar.as_ref() {
                    bar.view(&bar_ctx, cx)
                } else {
                    self.status_bar.view(&bar_ctx, cx)
                }
            }
        };

        let mut root_el = el()
            .key("harness-root")
            .w_full()
            .h_full()
            .child(self.backdrop_view(&look))
            .child(
                el().key("harness-bar-layer")
                    .absolute(bar_rect.x, bar_rect.y)
                    .size(bar_rect.width, bar_rect.height)
                    .child(bar_content),
            );

        let has_active_popout = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_popout_owner()
            .is_some();
        if has_active_popout && let Some(panel) = self.luau_panel.as_ref() {
            root_el = root_el.child(
                el().key("harness-panel-layer")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .child(panel.view(ctx, cx)),
            );
        }

        if self.action_loop.launcher_visible {
            root_el = root_el.child(
                el().key("harness-launcher-layer")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .child(self.start_menu.view(ctx, cx)),
            );
        }

        if self.active_modal.is_open()
            && let Some(modal) = self.luau_modal.as_ref()
        {
            root_el = root_el.child(
                el().key("harness-modal-layer")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .child(modal.view(ctx, cx)),
            );
        }

        if let Some(hud) = self.luau_hud.as_ref() {
            root_el = root_el.child(
                el().key("harness-hud-layer")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .child(hud.view(ctx, cx)),
            );
        }

        if self.action_loop.toasts_visible && notification_toasts_should_be_visible(&ctx.snapshot) {
            root_el = root_el.child(
                el().key("harness-toasts-layer")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .child(self.toasts.view(ctx, cx)),
            );
        }

        if self.action_loop.capture_hud_visible {
            root_el = root_el.child(
                el().key("harness-capture-hud-layer")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .child(self.capture_hud.view(ctx, cx)),
            );
        }

        if let Some(tip) = self.tooltip_view(&look) {
            root_el = root_el.child(tip);
        }

        root_el
    }

    fn on_key(
        &mut self,
        ctx: &SurfaceContext,
        key: &KeyEvent,
        tx: &mut Tx,
        dispatcher: &ShellDispatcher,
    ) -> bool {
        if self.active_modal.is_open()
            && let Some(modal) = self.luau_modal.as_mut()
        {
            return modal.on_key(ctx, key, tx, dispatcher);
        }
        if self.action_loop.launcher_visible {
            return self.start_menu.on_key(ctx, key, tx, dispatcher);
        }
        let has_popout = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_popout_owner()
            .is_some();
        if has_popout && let Some(panel) = self.luau_panel.as_mut() {
            return panel.on_key(ctx, key, tx, dispatcher);
        }
        false
    }

    fn on_command(
        &mut self,
        action: &str,
        args: &[String],
        dispatcher: &ShellDispatcher,
    ) -> Result<Value, String> {
        match action {
            "scene" => {
                let name = args.first().map(String::as_str).unwrap_or("bar");
                self.apply_scene(name);
                Ok(json!({ "scene": name }))
            }
            "poll" => {
                let t_secs = args
                    .first()
                    .and_then(|s| s.parse::<f64>().ok())
                    .unwrap_or(0.0);
                let changed = self.poll_tick(t_secs, dispatcher);
                Ok(json!({ "changed": changed }))
            }
            "sync_context" => Ok(json!({ "ok": true })),
            "open_panel" => {
                let ext_id = args
                    .first()
                    .ok_or_else(|| "open_panel requires an extension id".to_owned())?;
                self.queue_open_panel(ext_id);
                Ok(json!({ "panel": ext_id }))
            }
            "open_modal" => {
                let id = args
                    .first()
                    .ok_or_else(|| "open_modal requires a modal id or alias".to_owned())?;
                let ok = self.action_loop.open_extension_modal(
                    id,
                    self.extensions.as_ref(),
                    &self.active_modal,
                    &self.popups,
                );
                self.refresh_telemetry();
                Ok(json!({ "opened": ok }))
            }
            "trigger_event" => {
                let topic = args
                    .first()
                    .ok_or_else(|| "trigger_event requires a topic".to_owned())?;
                let payload = args
                    .get(1)
                    .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                    .unwrap_or_else(|| json!({}));
                let notified = if let Some(ext_mgr) = self.extensions.as_ref() {
                    let mut mgr = ext_mgr
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    mgr.deliver_event(topic, payload)
                } else {
                    Vec::new()
                };
                self.refresh_telemetry();
                Ok(json!({ "notified": notified }))
            }
            "telemetry" => Ok(self
                .telemetry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()),
            other => Err(format!("unknown harness command `{other}`")),
        }
    }
}

fn harness_view(host: &ComponentHost, cx: &mut Cx<ComponentHost>) -> El {
    host.component.view(&host.ctx, cx)
}

fn harness_poll(host: &mut ComponentHost, t: f64, _tx: &mut Tx) -> bool {
    let changed = host
        .component
        .on_command("poll", &[t.to_string()], &host.dispatcher)
        .ok()
        .and_then(|v| v.get("changed").and_then(Value::as_bool))
        .unwrap_or(false);
    // Keep `host.ctx` synchronized with the latest `ServiceHub` snapshot and popout state.
    if let Ok(telem) = host
        .component
        .on_command("telemetry", &[], &host.dispatcher)
    {
        let next_owner = telem
            .get("active_popout")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| {
                telem
                    .get("launcher_visible")
                    .and_then(Value::as_bool)
                    .filter(|v| *v)
                    .map(|_| "launcher".to_owned())
            });
        if host.ctx.active_popout_owner != next_owner {
            host.ctx.active_popout_owner = next_owner;
        }
    }
    changed
}

fn harness_on_key(host: &mut ComponentHost, key: &KeyEvent, tx: &mut Tx) -> bool {
    host.component.on_key(&host.ctx, key, tx, &host.dispatcher)
}

/// Builds a configured [`rune::App<ComponentHost>`] ready to run headlessly (or interactively) with
/// all Rune tooling flags (`--snap`, `--tree`, `--script`, `--crop`, `--strip`, `--video`, etc.).
///
/// # Errors
/// Returns an error if initializing the harness host or loading a custom wallpaper fails.
pub fn build_app(
    config: HarnessConfig,
    rune_args: Option<Vec<String>>,
) -> Result<App<ComponentHost>> {
    let size = config.viewport_size;
    let embedded_fonts = config.embedded_fonts;
    let install_tree_hook = config.install_tree_hook;

    let families = if embedded_fonts {
        ("Inter", "ui-monospace")
    } else {
        shell_fonts().app_families()
    };

    let is_live = matches!(config.mode, HarnessMode::Live);
    let hub = if is_live {
        let live_hub = ServiceHub::new();
        live_hub.start_background_watchers();
        live_hub.start_session_services();
        live_hub
    } else {
        ServiceHub::offline()
    };
    let (host, live_state) = build_host_with_hub(config, hub)?;

    if install_tree_hook {
        let live_for_hook = Arc::new(live_state);
        rune::tooling::set_tree_hook(move |tree: &mut Value| {
            if let Value::Object(map) = tree {
                map.insert("kylver".to_owned(), live_for_hook.snapshot_json());
            }
        });
    }

    let mut spec = AppSpec::new(
        "Kylver Shell Harness",
        size,
        || unreachable!("App::init overrides AppSpec::init"),
        harness_view,
    );
    spec.scenes = SCENES;
    spec.families = families;
    spec.poll = Some(harness_poll);
    spec.on_key = Some(harness_on_key);

    let mut app = App::new(spec)
        .init(move || host)
        .font_smoothing(FontSmoothing::Off);

    if let Some(args) = rune_args {
        app = app.args(args);
    }

    Ok(app)
}

/// Companion wrapper state keeping [`ComponentHost`] and [`ServiceHub`] snapshot sync automatic
/// during `poll` without requiring downcasting `Box<dyn ShellComponent>`.
///
/// Exposed primarily for in-process CPU-only integration tests via [`HeadlessHarness`].
pub struct HeadlessHarness {
    runtime: Runtime<ComponentHost>,
    live_state: LiveTreeState,
    virtual_time_s: f64,
    viewport_size: (f32, f32),
    scale: f32,
}

impl HeadlessHarness {
    /// Launches a deterministic CPU-only headless runtime directly in process (zero GPU, zero
    /// display server, zero subprocesses) ideal for `cargo test`.
    ///
    /// # Errors
    /// Returns an error if building the harness host fails.
    pub fn new(mut config: HarnessConfig) -> Result<Self> {
        config.install_tree_hook = false;
        let size = config.viewport_size;
        let scale = config.scale;
        let is_live = matches!(config.mode, HarnessMode::Live);

        // Build a ServiceHub reference alongside the ComponentHost so we can sync `host.ctx`
        // directly on every tick without needing `Any` downcasting on `dyn ShellComponent`.
        let hub = if is_live {
            let live_hub = ServiceHub::new();
            live_hub.start_background_watchers();
            live_hub.start_session_services();
            live_hub
        } else {
            ServiceHub::offline()
        };
        let (host, live_state) = build_host_with_hub(config.clone(), hub)?;

        let families = if config.embedded_fonts {
            ("Inter", "ui-monospace")
        } else {
            shell_fonts().app_families()
        };

        let mut spec = AppSpec::new(
            "Kylver Shell Harness",
            size,
            || unreachable!("App::init overrides AppSpec::init"),
            harness_view,
        );
        spec.scenes = SCENES;
        spec.families = families;
        spec.poll = Some(harness_poll);
        spec.on_key = Some(harness_on_key);

        let app = App::new(spec)
            .init(move || host)
            .font_smoothing(FontSmoothing::Off);

        let mut runtime = app.headless_runtime(size, Env::new(true, scale));
        runtime.set_font_smoothing(FontSmoothing::Off);

        let mut harness = Self {
            runtime,
            live_state,
            virtual_time_s: 0.0,
            viewport_size: size,
            scale,
        };
        harness.settle();
        Ok(harness)
    }

    /// Runs a named scene (matching `--scene <name>`) and settles layout + actions.
    pub fn set_scene(&mut self, scene_name: &str) {
        let name = scene_name.to_owned();
        let _ = self.runtime.update_if(|host, _| {
            let _ = host
                .component
                .on_command("scene", &[name], &host.dispatcher);
            true
        });
        self.settle();
    }

    /// Triggers a synthetic extension event `(topic, payload)` and settles.
    pub fn trigger_event(&mut self, topic: &str, payload: Value) {
        let t = topic.to_owned();
        let p = payload.to_string();
        let _ = self.runtime.update_if(|host, _| {
            let _ = host
                .component
                .on_command("trigger_event", &[t, p], &host.dispatcher);
            true
        });
        self.settle();
    }

    /// Steps the virtual clock forward by `dt` seconds, running `poll`, syncing [`ServiceHub`]
    /// snapshots, and executing one Rune layout/draw frame.
    pub fn step(&mut self, dt: f64) {
        self.virtual_time_s += dt.max(0.0);
        let t = self.virtual_time_s;
        let hub = self.live_state.hub.clone();
        let _ = self.runtime.update_if(|host, tx| {
            let polled = harness_poll(host, t, tx);
            let next_snap = Arc::new(hub.snapshot());
            let snap_changed = host.ctx.snapshot.revision != next_snap.revision;
            if snap_changed {
                host.ctx.snapshot = next_snap;
            }
            polled || snap_changed
        });
        let _ = self.runtime.frame(dt);
    }

    /// Advances virtual time by `duration` in deterministic 16ms frames.
    pub fn advance(&mut self, duration: Duration) {
        let total_ms = duration.as_millis() as u64;
        let step_ms = 50u64;
        let mut remaining = total_ms;
        while remaining > 0 {
            let chunk = remaining.min(step_ms);
            remaining -= chunk;
            self.step(chunk as f64 / 1000.0);
        }
        self.settle();
    }

    /// Runs several short settle frames so `on_layout` anchor callbacks and queued actions finish.
    pub fn settle(&mut self) {
        for _ in 0..4 {
            self.step(0.016);
        }
    }

    /// Clicks logical viewport point `(x, y)` with the primary pointer button and settles.
    pub fn click_point(&mut self, x: f32, y: f32) {
        self.runtime.pointer_move(x, y);
        self.step(0.016);
        self.runtime.pointer_down(x, y);
        self.step(0.016);
        self.runtime.pointer_up(x, y);
        self.settle();
    }

    /// Clicks logical viewport point `(x, y)` with the secondary (right) pointer button and settles.
    pub fn secondary_click_point(&mut self, x: f32, y: f32) {
        self.runtime.pointer_move(x, y);
        self.step(0.016);
        self.runtime.secondary_down(x, y);
        self.step(0.016);
        self.runtime.secondary_up(x, y);
        self.settle();
    }

    /// Right-clicks the center of the laid-out element with Rune `.key(key)`.
    pub fn secondary_click_key(&mut self, key: &str) -> bool {
        let Some([x, y, w, h]) = self.element_rect(key) else {
            return false;
        };
        self.secondary_click_point(x + w * 0.5, y + h * 0.5);
        true
    }

    /// Returns all currently laid-out Rune elements in the headless runtime.
    #[must_use]
    pub fn elements(&self) -> Vec<rune::ElementInfo> {
        self.runtime.elements()
    }

    /// Finds the laid-out rect `[x, y, width, height]` of an element by Rune `.key(...)`.
    #[must_use]
    pub fn element_rect(&self, key: &str) -> Option<[f32; 4]> {
        self.runtime
            .elements()
            .into_iter()
            .find(|el| el.key.as_deref() == Some(key) && !el.exiting)
            .map(|el| el.rect)
    }

    /// Clicks the center of the laid-out element with Rune `.key(key)`.
    ///
    /// Returns `true` if the element was found and clicked.
    pub fn click_key(&mut self, key: &str) -> bool {
        let Some([x, y, w, h]) = self.element_rect(key) else {
            return false;
        };
        self.click_point(x + w * 0.5, y + h * 0.5);
        true
    }

    /// Clicks the center of a Luau bar extension's recorded anchor (`luau-bar-anchor:<ext_id>`).
    pub fn click_extension(&mut self, ext_id: &str) -> bool {
        let key = format!("luau-bar-anchor:{ext_id}");
        if self.click_key(&key) {
            return true;
        }
        if let Some(rect) = self.anchor_rect(ext_id) {
            self.click_point(rect.x + rect.width * 0.5, rect.y + rect.height * 0.5);
            return true;
        }
        false
    }

    /// Sends a mouse wheel event at logical viewport point `(x, y)` with Rune-signed deltas
    /// `(dx, dy)` (`dy > 0` = scroll up, `dy < 0` = scroll down) and settles.
    pub fn scroll_point(&mut self, x: f32, y: f32, dx: f32, dy: f32) {
        self.runtime.pointer_move(x, y);
        self.step(0.016);
        self.runtime.wheel_xy(x, y, dx, dy);
        self.settle();
    }

    /// Sends a mouse wheel event over a Luau bar extension's recorded anchor and settles.
    pub fn scroll_extension(&mut self, ext_id: &str, dx: f32, dy: f32) -> bool {
        let key = format!("luau-bar-anchor:{ext_id}");
        if let Some([x, y, w, h]) = self.element_rect(&key) {
            self.scroll_point(x + w * 0.5, y + h * 0.5, dx, dy);
            return true;
        }
        if let Some(rect) = self.anchor_rect(ext_id) {
            self.scroll_point(
                rect.x + rect.width * 0.5,
                rect.y + rect.height * 0.5,
                dx,
                dy,
            );
            return true;
        }
        false
    }

    /// Drags the primary pointer button from `(x0, y0)` to `(x1, y1)` and settles.
    pub fn drag_points(&mut self, x0: f32, y0: f32, x1: f32, y1: f32) {
        self.runtime.pointer_move(x0, y0);
        self.step(0.016);
        self.runtime.pointer_down(x0, y0);
        self.step(0.016);
        self.runtime.pointer_move(x1, y1);
        self.step(0.016);
        self.runtime.pointer_up(x1, y1);
        self.settle();
    }

    /// Sends a single keyboard key press + release and settles.
    pub fn press_key(&mut self, key: Key) {
        let event = KeyEvent {
            key,
            mods: Mods::default(),
        };
        self.runtime.key(event.clone());
        self.step(0.016);
        let _ = self.runtime.key_up(event);
        self.settle();
    }

    /// Returns the recorded [`LogicalRect`] for a bar extension from `BarAnchorRegistry`.
    #[must_use]
    pub fn anchor_rect(&self, ext_id: &str) -> Option<LogicalRect> {
        let telem = self.telemetry();
        let entry = telem.get("bar_anchors")?.get(ext_id)?;
        Some(LogicalRect {
            x: entry.get("x")?.as_f64()? as f32,
            y: entry.get("y")?.as_f64()? as f32,
            width: entry.get("width")?.as_f64()? as f32,
            height: entry.get("height")?.as_f64()? as f32,
        })
    }

    /// Returns the latest Kylver harness telemetry JSON snapshot (including live post-layout
    /// `bar_anchors`, `active_popout`, `active_modal`, and `dispatched_actions`).
    #[must_use]
    pub fn telemetry(&self) -> Value {
        self.live_state.snapshot_json()
    }

    /// Returns a reference to the underlying [`ServiceHub`] for mid-test fixture mutations.
    #[must_use]
    pub const fn hub(&self) -> &ServiceHub {
        &self.live_state.hub
    }

    /// Returns the number of Rune draw instances emitted on the latest frame.
    #[must_use]
    pub fn instance_count(&self) -> usize {
        self.runtime.instances.len()
    }

    /// Returns the Rune draw [`rune::render::Instance`] stream emitted on the latest frame.
    #[must_use]
    pub fn instances(&self) -> &[rune::render::Instance] {
        &self.runtime.instances
    }

    /// Rasterizes the current Rune [`rune::render::Instance`] stream and CPU `R8` glyph atlas into
    /// a pure-software RGBA image encoded as PNG bytes (zero GPU dependencies).
    ///
    /// # Errors
    /// Returns an error if PNG encoding fails.
    pub fn render_software_png(&self) -> Result<Vec<u8>> {
        let width = (self.viewport_size.0 * self.scale).round().max(1.0) as u32;
        let height = (self.viewport_size.1 * self.scale).round().max(1.0) as u32;
        let mut canvas = RgbaImage::from_pixel(width, height, Rgba([0, 0, 0, 255]));

        let atlas_w = rune::text::ATLAS_SIZE as usize;
        let atlas_data = &self.runtime.text.atlas.data;
        let atlas_h = atlas_data.len().checked_div(atlas_w).unwrap_or(0);

        for inst in &self.runtime.instances {
            let [rx, ry, rw, rh] = inst.rect;
            if !rx.is_finite()
                || !ry.is_finite()
                || !rw.is_finite()
                || !rh.is_finite()
                || rw <= 0.0
                || rh <= 0.0
            {
                continue;
            }
            let [cx0, cy0, cx1, cy1] = inst.clip;
            let x0 = (rx * self.scale).max(cx0 * self.scale).max(0.0).floor() as u32;
            let y0 = (ry * self.scale).max(cy0 * self.scale).max(0.0).floor() as u32;
            let x1 = ((rx + rw) * self.scale)
                .min(cx1 * self.scale)
                .min(width as f32)
                .ceil() as u32;
            let y1 = ((ry + rh) * self.scale)
                .min(cy1 * self.scale)
                .min(height as f32)
                .ceil() as u32;
            if x0 >= x1 || y0 >= y1 {
                continue;
            }

            let kind = inst.params[1].round() as i32;
            let fill = inst.fill;
            let is_glyph = kind == 1
                && atlas_w > 0
                && atlas_h > 0
                && inst.uv[2] > inst.uv[0]
                && inst.uv[3] > inst.uv[1];

            if is_glyph && fill[3] > 0.0 {
                let inv_w = 1.0 / (rw * self.scale).max(1.0);
                let inv_h = 1.0 / (rh * self.scale).max(1.0);
                let px_x0 = rx * self.scale;
                let px_y0 = ry * self.scale;
                for py in y0..y1 {
                    let ty = ((py as f32 + 0.5 - px_y0) * inv_h).clamp(0.0, 1.0);
                    let v = inst.uv[1] + ty * (inst.uv[3] - inst.uv[1]);
                    let ay = ((v * atlas_h as f32).floor() as usize).min(atlas_h.saturating_sub(1));
                    let row_off = ay * atlas_w;
                    for px in x0..x1 {
                        let tx = ((px as f32 + 0.5 - px_x0) * inv_w).clamp(0.0, 1.0);
                        let u = inst.uv[0] + tx * (inst.uv[2] - inst.uv[0]);
                        let ax =
                            ((u * atlas_w as f32).floor() as usize).min(atlas_w.saturating_sub(1));
                        let cov = atlas_data
                            .get(row_off + ax)
                            .map_or(0.0, |&b| f32::from(b) / 255.0);
                        let alpha = (fill[3] * cov).clamp(0.0, 1.0);
                        if alpha > 0.0 {
                            blend_pixel(canvas.get_pixel_mut(px, py), fill, alpha);
                        }
                    }
                }
            } else if fill[3] > 0.0 {
                let alpha = fill[3].clamp(0.0, 1.0);
                for py in y0..y1 {
                    for px in x0..x1 {
                        blend_pixel(canvas.get_pixel_mut(px, py), fill, alpha);
                    }
                }
            }

            let bw = (inst.params[0] * self.scale).round().max(0.0) as u32;
            let border = inst.border;
            if bw > 0 && border[3] > 0.0 && !is_glyph {
                let alpha = border[3].clamp(0.0, 1.0);
                for py in y0..y1 {
                    let is_h_edge = py < y0.saturating_add(bw) || py.saturating_add(bw) >= y1;
                    for px in x0..x1 {
                        if is_h_edge || px < x0.saturating_add(bw) || px.saturating_add(bw) >= x1 {
                            blend_pixel(canvas.get_pixel_mut(px, py), border, alpha);
                        }
                    }
                }
            }
        }

        let mut png_bytes = Vec::new();
        canvas
            .write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
            .context("encode headless software PNG")?;
        Ok(png_bytes)
    }
}

fn blend_pixel(dst: &mut Rgba<u8>, src: [f32; 4], alpha: f32) {
    let inv = 1.0 - alpha;
    let sr = (src[0].clamp(0.0, 1.0) * 255.0) * alpha;
    let sg = (src[1].clamp(0.0, 1.0) * 255.0) * alpha;
    let sb = (src[2].clamp(0.0, 1.0) * 255.0) * alpha;
    dst[0] = (sr + f32::from(dst[0]) * inv).round().clamp(0.0, 255.0) as u8;
    dst[1] = (sg + f32::from(dst[1]) * inv).round().clamp(0.0, 255.0) as u8;
    dst[2] = (sb + f32::from(dst[2]) * inv).round().clamp(0.0, 255.0) as u8;
    dst[3] = 255;
}

/// Builds a [`ComponentHost`] backed by an explicit caller-provided [`ServiceHub`].
fn build_host_with_hub(
    config: HarnessConfig,
    hub: ServiceHub,
) -> Result<(ComponentHost, LiveTreeState)> {
    let is_live = matches!(config.mode, HarnessMode::Live);

    let initial_compositor = match config.mode {
        HarnessMode::Offline(profile) => {
            apply_fixture(&hub, profile, config.viewport_size, config.scale);
            Some(build_compositor_snapshot(
                profile,
                config.viewport_size,
                config.scale,
            ))
        }
        HarnessMode::Live => None,
    };

    apply_config_overrides(&hub, &config);

    if let Some(preset) = config.theme_preset.as_deref()
        && let Err(err) = hub.apply_theme_preset(preset)
    {
        warn!(preset, error = %err, "failed to apply requested Kylver theme preset");
    }

    let wallpaper_pixels = match config.wallpaper_path.as_deref() {
        Some(path) => Some(load_wallpaper_pixels(path)?),
        None => None,
    };

    let (action_tx, action_rx) = mpsc::channel::<ShellAction>();
    let dispatcher = ShellDispatcher::from_mpsc(action_tx);
    let bar_anchors = Arc::new(BarAnchorRegistry::new());
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let active_modal = ActiveModalState::new();

    let mut extensions: Option<Arc<Mutex<ExtensionManager>>> = None;
    let mut bridge: Option<Arc<RealHostBridge>> = None;
    let mut ext_event_guard: Option<ExtensionEventGuard> = None;
    let mut loaded_extensions = Vec::new();
    let mut extension_load_errors = Vec::new();
    let mut right_indicators = None;
    let mut luau_status_bar = None;
    let mut luau_panel = None;
    let mut luau_modal = None;
    let mut luau_hud = None;

    if !config.no_extensions {
        let bundled_dir = config
            .extensions_dir
            .clone()
            .filter(|p| p.is_dir())
            .or_else(|| {
                if config.extensions_dir.is_some() {
                    None
                } else {
                    discover_bundled_extensions_dir()
                }
            });
        let user_dir = if is_live {
            discover_user_extensions_dir().filter(|p| p.is_dir())
        } else {
            None
        };

        if bundled_dir.is_some() || user_dir.is_some() {
            let real_bridge = Arc::new(
                RealHostBridge::new(hub.clone(), dispatcher.clone(), Arc::clone(&popups))
                    .with_active_modal(active_modal.clone())
                    .with_bar_anchors(Arc::clone(&bar_anchors))
                    .with_offline_io_sandbox(!is_live)
                    .with_virtual_timers(!is_live),
            );
            let ext_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
                Arc::clone(&real_bridge) as Arc<dyn HostBridge>,
                bundled_dir,
                user_dir,
            )));
            real_bridge.attach_extensions(&ext_mgr);

            {
                let mut mgr = ext_mgr
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let errs = mgr.discover_and_load();
                for err in errs {
                    extension_load_errors.push(err.to_string());
                }
                if let Some(allowlist) = config.only_extensions.as_ref() {
                    let to_disable: Vec<String> = mgr
                        .list_extensions()
                        .into_iter()
                        .map(|ext| ext.id)
                        .filter(|id| !allowlist.iter().any(|allowed| allowed == id))
                        .collect();
                    for id in to_disable {
                        let _ = mgr.set_enabled(&id, false);
                    }
                }
                loaded_extensions = mgr
                    .list_extensions()
                    .into_iter()
                    .filter(|ext| ext.status == kylver_luau::ExtensionStatus::Active)
                    .map(|ext| ext.id)
                    .collect();
                loaded_extensions.sort();
                real_bridge.refresh_modal_cache_from(&mgr);
            }

            ext_event_guard = Some(wire_service_events_to_extensions(
                &hub,
                Arc::clone(&ext_mgr),
                dispatcher.clone(),
            ));

            let composer = LuauBarExtensions::new(
                Arc::clone(&ext_mgr),
                Arc::clone(&bar_anchors),
                dispatcher.clone(),
            );
            right_indicators = Some(composer.right_indicators_hook_for::<ComponentHost>());
            luau_status_bar = Some(LuauStatusBar::new("bar:DP-1", composer));
            luau_panel = Some(LuauPanelSurface::new(
                Arc::clone(&ext_mgr),
                Arc::clone(&popups),
                Arc::clone(&bar_anchors),
                dispatcher.clone(),
            ));
            luau_modal = Some(LuauModalSurface::new(
                Arc::clone(&ext_mgr),
                active_modal.clone(),
                dispatcher.clone(),
            ));
            luau_hud = Some(LuauHudSurface::new(
                Arc::clone(&ext_mgr),
                dispatcher.clone(),
            ));

            extensions = Some(ext_mgr);
            bridge = Some(real_bridge);
        }
    }

    let output = OutputInfo::new(
        1,
        "DP-1",
        config.viewport_size.0,
        config.viewport_size.1,
        config.scale,
        144_000,
    );

    let mut status_bar = StatusBar::for_output(&output);
    if let Some(hook) = right_indicators {
        status_bar = status_bar.with_right_indicators(hook);
    }
    if let Some((nw, nh)) = config.notch {
        status_bar = status_bar.with_notch(Some(NotchSpec {
            connector: "DP-1".to_owned(),
            width: nw,
            height: nh,
            edge: BarEdge::Top,
            notch_floor: None,
        }));
    }

    let mut action_loop = HarnessActionLoop::new(action_rx, initial_compositor);
    action_loop.launcher_visible = config.show_launcher;
    action_loop.toasts_visible = config.show_toasts;
    action_loop.capture_hud_visible = config.show_capture_hud
        || matches!(config.mode, HarnessMode::Offline(FixtureProfile::Recording));

    if let Some(modal_id) = config.open_modal.as_deref() {
        let _ =
            action_loop.open_extension_modal(modal_id, extensions.as_ref(), &active_modal, &popups);
    }

    if let Some(ext_mgr) = extensions.as_ref()
        && !config.trigger_events.is_empty()
    {
        let mut mgr = ext_mgr
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (topic, payload) in &config.trigger_events {
            let _ = mgr.deliver_event(topic, payload.clone());
        }
    }

    let snap = Arc::new(hub.snapshot());
    let start_menu = StartMenu::from_snapshot(&snap);
    let toasts = NotificationToastSurface::new(hub.clone());
    let capture_hud = CaptureHudSurface::new();
    let telemetry = Arc::new(Mutex::new(json!({})));

    let pending_open_panel = config.open_panel.clone();
    let bar_mode = config.bar_mode;
    let last_seen_revision = snap.revision;

    let live_state = LiveTreeState {
        hub: hub.clone(),
        bar_anchors: Arc::clone(&bar_anchors),
        popups: Arc::clone(&popups),
        active_modal: active_modal.clone(),
        telemetry: Arc::clone(&telemetry),
    };

    let component = ShellHarnessComponent {
        hub,
        config,
        bar_mode,
        status_bar,
        luau_status_bar,
        luau_panel,
        luau_modal,
        luau_hud,
        toasts,
        capture_hud,
        start_menu,
        extensions,
        bridge,
        bar_anchors,
        popups,
        active_modal,
        action_loop,
        telemetry,
        loaded_extensions,
        extension_load_errors,
        pending_open_panel,
        pending_open_panel_delay_frames: 1,
        last_seen_revision,
        wallpaper_pixels,
        _ext_event_guard: ext_event_guard,
    };
    component.refresh_telemetry();

    let ctx = SurfaceContext::new(
        "shell-harness",
        snap,
        Some(output),
        component.config.viewport_size,
        component.config.scale,
        true,
    );
    let host = ComponentHost::new(Box::new(component), ctx, dispatcher);
    Ok((host, live_state))
}

fn apply_config_overrides(hub: &ServiceHub, config: &HarnessConfig) {
    let mut shell_cfg: ShellConfig = hub.snapshot().config;
    if let Some(edge) = config.edge {
        shell_cfg.bar.position = edge;
    }
    if let Some(floating) = config.floating {
        shell_cfg.bar.floating = floating;
    }
    if let Some(bg) = config.bar_background {
        shell_cfg.bar.background = bg;
    }
    if let Some(scale) = config.bar_height_scale {
        shell_cfg.bar.bar_height_scale = scale;
    }
    shell_cfg.bar = shell_cfg.bar.normalized();
    hub.set_config(shell_cfg);
}

fn load_wallpaper_pixels(path: &Path) -> Result<Pixels> {
    let img = image::open(path)
        .with_context(|| format!("failed to decode wallpaper image {}", path.display()))?
        .to_rgba8();
    let (w, h) = img.dimensions();
    Ok(Pixels::from_rgba(w, h, img.into_raw()))
}
