// SPDX-License-Identifier: MIT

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
mod host;
pub use host::OfflinePanels;
mod layers;
mod scene_transitions;
pub mod scenes;

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use image::{ImageFormat, RgbaImage};
use kylver_kit::fonts::shell_fonts;
use kylver_luau::ExtensionManager;
use kylver_services::{BarBackgroundMode, ServiceHub};
use kylver_shell_core::{
    ActiveModalState, BarAnchorRegistry, BarEdge, ComponentHost, DEFAULT_OUTPUT_HEIGHT,
    DEFAULT_OUTPUT_WIDTH, ExtensionEventGuard, LogicalRect, PanelRole, PopupCoordinator,
    RealHostBridge, ShellComponent, ShellDispatcher, SurfaceContext, SurfaceLayer,
    SurfacePlacement, SurfaceSpec,
};
use kylver_shell_ui::{
    CaptureHudSurface, LuauHudSurface, LuauModalSurface, LuauPanelSurface, LuauStatusBar,
    NotificationToastSurface, StartMenu, StatusBar,
};
use rune::{App, AppSpec, Cx, El, Env, FontSmoothing, Key, KeyEvent, Mods, Pixels, Runtime, Tx};
use serde_json::{Value, json};

use crate::action_loop::HarnessActionLoop;
use crate::fixtures::FixtureProfile;
use crate::host::{build_host_with_hub, service_hub};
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

fn anchor_map(registry: &BarAnchorRegistry) -> serde_json::Map<String, Value> {
    let mut anchors_map = serde_json::Map::new();
    for anchor in registry.anchors_for_monitor(Some("DP-1"), Some(1)) {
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
    anchors_map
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
            let anchors_map = anchor_map(&self.bar_anchors);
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
        let hub = service_hub(config.mode);
        let (host, live) = build_host_with_hub(config, hub)?;
        Ok((host, live.telemetry))
    }

    fn queue_open_panel(&mut self, ext_id: &str) {
        self.pending_open_panel = Some(ext_id.to_owned());
        self.pending_open_panel_delay_frames = 1;
    }

    fn poll_tick(&mut self, t_secs: f64, dispatcher: &ShellDispatcher) -> bool {
        let mut changed = self.advance_timers(t_secs);
        if self.action_loop.drain(
            &self.hub,
            self.extensions.as_ref(),
            &self.popups,
            &self.active_modal,
            dispatcher,
        ) {
            changed = true;
        }

        if self.poll_pending_panel() {
            changed = true;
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

    fn advance_timers(&self, t_secs: f64) -> bool {
        let Some(bridge) = self.bridge.as_ref() else {
            return false;
        };
        let elapsed_ms = if t_secs.is_finite() && t_secs > 0.0 {
            (t_secs * 1000.0).round() as u64
        } else {
            0
        };
        bridge.advance_virtual_timers(elapsed_ms) > 0
    }

    fn poll_pending_panel(&mut self) -> bool {
        let Some(ext_id) = self.pending_open_panel.clone() else {
            return false;
        };
        if self.pending_open_panel_delay_frames > 0 {
            self.pending_open_panel_delay_frames -= 1;
            return true;
        }
        self.pending_open_panel = None;
        let spec = self.bar_anchors.luau_panel_spec(
            &ext_id,
            &self.hub.snapshot(),
            (Some("DP-1"), self.config.viewport_size),
        );
        self.action_loop.open_panel_spec(spec, &self.popups);
        true
    }

    fn refresh_telemetry(&self) {
        let snap = self.hub.snapshot();
        let anchors_map = anchor_map(&self.bar_anchors);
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
        self.compose_view(ctx, cx)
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

    let hub = service_hub(config.mode);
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

        // Build a ServiceHub reference alongside the ComponentHost so we can sync `host.ctx`
        // directly on every tick without needing `Any` downcasting on `dyn ShellComponent`.
        let hub = service_hub(config.mode);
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

    /// Rasterizes the current Rune [`rune::render::Instance`] stream, glyph atlas, and image atlas
    /// into a pure-software RGBA image via [`rune::render::cpu_boot`] and encodes it as PNG bytes
    /// (zero GPU dependencies, exact Rune shader/instance ABI).
    ///
    /// # Errors
    /// Returns an error if CPU rasterization or PNG encoding fails.
    pub fn render_software_png(&self) -> Result<Vec<u8>> {
        let (canvas, _report) = self.render_software_rgba()?;
        let mut png_bytes = Vec::new();
        canvas
            .write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
            .context("encode headless software PNG")?;
        Ok(png_bytes)
    }

    fn render_software_rgba(&self) -> Result<(RgbaImage, rune::render::cpu_boot::Report)> {
        render_runtime(&self.runtime, self.viewport_size, self.scale)
    }
}

pub fn render_runtime<S: 'static>(
    runtime: &Runtime<S>,
    viewport_size: (f32, f32),
    scale: f32,
) -> Result<(RgbaImage, rune::render::cpu_boot::Report)> {
    let width = (viewport_size.0 * scale).round().max(1.0) as u32;
    let height = (viewport_size.1 * scale).round().max(1.0) as u32;
    let clear = {
        let c = runtime.clear_color();
        if c[3] > 0.0 { c } else { [0.0, 0.0, 0.0, 1.0] }
    };

    let scene = rune::render::cpu_boot::Scene::new(
        &runtime.instances,
        &runtime.text.atlas,
        &runtime.images,
        (width, height),
        clear,
    )
    .fade_stops(runtime.fade_stops())
    .srgb_blend(runtime.srgb_blend())
    .font_smoothing(runtime.font_smoothing())
    .degraded(true);

    let mut bgra = vec![0u8; width as usize * height as usize * 4];
    let mut target = rune::render::cpu_boot::Target::new(&mut bgra, width, height);
    let report = rune::render::cpu_boot::paint(&scene, &mut target, 1)
        .map_err(|why| anyhow!("Rune cpu_boot software rasterization failed: {why:?}"))?;

    // `cpu_boot::paint` writes BGRA8; swap B and R channels for PNG RGBA8 encoding.
    for px in bgra.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    let canvas = RgbaImage::from_raw(width, height, bgra)
        .context("construct RGBA image from Rune cpu_boot buffer")?;
    Ok((canvas, report))
}

#[cfg(test)]
mod tests {
    mod accessibility;
    mod bar_layout;
    mod bar_overflow;
    mod portal_picker;
    mod tray;

    use std::collections::HashSet;

    use super::*;

    fn floating_bar(edge: BarEdge) -> HeadlessHarness {
        HeadlessHarness::new(HarnessConfig {
            mode: HarnessMode::Offline(FixtureProfile::Rich),
            edge: Some(edge),
            floating: Some(true),
            extensions_dir: Some(
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions"),
            ),
            embedded_fonts: true,
            install_tree_hook: false,
            ..HarnessConfig::default()
        })
        .expect("floating bar")
    }

    fn check_hover_bounds(key: &str) {
        for edge in [BarEdge::Bottom, BarEdge::Right] {
            let mut harness = floating_bar(edge);
            let button = harness.element_rect(key).expect("bar button");
            let [x, y, w, h] = button;
            harness.runtime.pointer_move(x + 0.5 * w, y + 0.5 * h);
            harness.settle();
            let telemetry = harness.telemetry();
            let action = telemetry["dispatched_actions"]
                .as_array()
                .expect("actions")
                .iter()
                .rev()
                .find(|a| a["kind"] == "ShowTooltip")
                .expect("hover tooltip");
            assert_eq!(action["is_panel"], false);
            let anchor: LogicalRect =
                serde_json::from_value(action["anchor_rect"].clone()).expect("tooltip bounds");
            assert_eq!(anchor.to_array(), button, "{edge:?} {key}");
        }
    }

    #[test]
    fn floating_bar_hover_reports_rendered_audio_bounds() {
        check_hover_bounds("luau-bar:kylver.audio:audio_bar_btn");
    }

    #[test]
    fn floating_bar_hover_reports_rendered_launcher_bounds() {
        check_hover_bounds("bar-launcher-btn");
    }

    fn check_drawer_motion(edge: BarEdge) {
        let mut harness = floating_bar(edge);
        let (x, y) = harness
            .runtime
            .find("luau-bar:kylver.tray:tray-chevron")
            .expect("tray chevron");
        let drawer = |h: &HeadlessHarness| {
            let (rect, alpha) = h
                .runtime
                .presented("luau-bar:kylver.tray:tray-drawer")
                .expect("tray drawer");
            (rect[2 + usize::from(edge.is_vertical())], alpha)
        };
        assert_eq!(drawer(&harness), (0.0, 0.0));
        for (px, py, opening) in [(x, y, true), (400.0, 400.0, false)] {
            harness.runtime.pointer_move(px, py);
            let mut previous = drawer(&harness);
            for _ in 0..6 {
                harness.step(1.0 / 60.0);
                let (extent, alpha) = drawer(&harness);
                assert!(
                    alpha > 0.0 && alpha < 1.0,
                    "{edge:?} snapped to {extent}, alpha {alpha}"
                );
                if opening {
                    assert!(extent > previous.0 && alpha > previous.1);
                } else {
                    assert!(extent < previous.0 && alpha < previous.1);
                }
                previous = (extent, alpha);
            }
            harness.advance(Duration::from_secs(1));
        }
        assert_eq!(drawer(&harness), (0.0, 0.0));
    }

    #[test]
    fn floating_bar_horizontal_tray_expands_and_fades() {
        check_drawer_motion(BarEdge::Bottom);
    }

    #[test]
    fn floating_bar_vertical_tray_expands_and_fades() {
        check_drawer_motion(BarEdge::Right);
    }

    #[test]
    fn render_software_png_at_2x_scale_rasterizes_real_glyphs_across_full_width() {
        let bundled = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("extensions");
        let cfg = HarnessConfig {
            mode: HarnessMode::Offline(FixtureProfile::Rich),
            bar_mode: BarMode::LuauStatusBar,
            viewport_size: (1280.0, 800.0),
            scale: 2.0,
            extensions_dir: Some(bundled),
            embedded_fonts: true,
            install_tree_hook: false,
            ..HarnessConfig::default()
        };
        let harness = HeadlessHarness::new(cfg).expect("init 2x harness");

        let (img, report) = harness
            .render_software_rgba()
            .expect("cpu_boot 2x software render");
        assert_eq!(img.dimensions(), (2560, 1600));
        assert!(
            report.glyph_px > 100,
            "expected real glyph atlas coverage pixels from Rune cpu_boot, got glyph_px={}",
            report.glyph_px
        );

        // Verify the right half of the top status bar (device x = 1800..2560, y = 0..64) has
        // multi-color rendered content — catching any double-scaling or coordinate bugs.
        let mut right_bar_colors = HashSet::new();
        for y in 0..64 {
            for x in 1800..2560 {
                right_bar_colors.insert(img.get_pixel(x, y).0);
                if right_bar_colors.len() >= 12 {
                    break;
                }
            }
        }
        assert!(
            right_bar_colors.len() >= 8,
            "2x status bar right zone must contain rich rendered pixels (got {} distinct colors)",
            right_bar_colors.len()
        );

        let png = harness
            .render_software_png()
            .expect("encode 2x software PNG");
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        let decoded = image::load_from_memory(&png)
            .expect("decode 2x PNG")
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (2560, 1600));
    }
}
