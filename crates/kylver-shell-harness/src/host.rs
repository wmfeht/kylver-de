// SPDX-License-Identifier: MIT

use anyhow::{Context, Result};
use kylver_luau::{ExtensionManager, HostBridge};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};

use kylver_services::{ServiceHub, ShellConfig};
use kylver_shell_core::{
    ActiveModalState, BarAnchorRegistry, BarEdge, ComponentHost, ExtensionEventGuard, NotchSpec,
    OutputInfo, PopupCoordinator, RealHostBridge, ShellAction, ShellComponent, ShellDispatcher,
    SurfaceContext, discover_bundled_extensions_dir, discover_user_extensions_dir,
    wire_service_events_to_extensions,
};
use kylver_shell_ui::{
    CaptureHudSurface, LuauBarExtensions, LuauHudSurface, LuauModalSurface, LuauPanelSurface,
    LuauStatusBar, NotificationToastSurface, OsdHudSurface, RightIndicatorsHook, StartMenu,
    StatusBar,
};
use rune::Pixels;
use serde_json::json;
use tracing::warn;

use super::{HarnessConfig, HarnessMode, LiveTreeState, ShellHarnessComponent};
use crate::action_loop::HarnessActionLoop;
use crate::fixtures::{FixtureProfile, apply_fixture, build_compositor_snapshot};

#[cfg(test)]
mod notifications;

mod panels;
pub use panels::OfflinePanels;

pub(super) fn service_hub(mode: HarnessMode) -> ServiceHub {
    if matches!(mode, HarnessMode::Live) {
        let live_hub = ServiceHub::new();
        live_hub.start_background_watchers();
        live_hub.start_session_services();
        live_hub
    } else {
        ServiceHub::offline()
    }
}

struct HostSetup {
    config: HarnessConfig,
    hub: ServiceHub,
    dispatcher: ShellDispatcher,
    bar_anchors: Arc<BarAnchorRegistry>,
    popups: Arc<Mutex<PopupCoordinator>>,
    active_modal: ActiveModalState,
    wallpaper_pixels: Option<Pixels>,
}

#[derive(Default)]
struct Extensions {
    manager: Option<Arc<Mutex<ExtensionManager>>>,
    bridge: Option<Arc<RealHostBridge>>,
    event_guard: Option<ExtensionEventGuard>,
    loaded: Vec<String>,
    errors: Vec<String>,
    right_indicators: Option<RightIndicatorsHook>,
    status_bar: Option<LuauStatusBar>,
    panel: Option<LuauPanelSurface>,
    modal: Option<LuauModalSurface>,
    hud: Option<LuauHudSurface>,
}

pub(super) fn build_host_with_hub(
    config: HarnessConfig,
    hub: ServiceHub,
) -> Result<(ComponentHost, LiveTreeState)> {
    let (setup, mut extensions, mut action_loop) = prepare(config, hub)?;
    extensions.event_guard = extensions.manager.as_ref().map(|manager| {
        wire_service_events_to_extensions(&setup.hub, Arc::clone(manager), setup.dispatcher.clone())
    });
    let (output, status_bar) = setup.status_bar(extensions.right_indicators.take());
    setup.apply_startup_actions(&mut action_loop, &extensions);
    Ok(setup.mount(extensions, action_loop, (output, status_bar)))
}

fn prepare(
    config: HarnessConfig,
    hub: ServiceHub,
) -> Result<(HostSetup, Extensions, HarnessActionLoop)> {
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

    let setup = HostSetup {
        config,
        hub,
        dispatcher,
        bar_anchors,
        popups,
        active_modal,
        wallpaper_pixels,
    };
    let extensions = setup.load_extensions();
    Ok((
        setup,
        extensions,
        HarnessActionLoop::new(action_rx, initial_compositor),
    ))
}

impl HostSetup {
    fn extension_dirs(&self) -> Option<(Option<PathBuf>, Option<PathBuf>)> {
        let config = &self.config;
        if config.no_extensions {
            return None;
        }
        let bundled_dir = match &config.extensions_dir {
            Some(path) => path.is_dir().then(|| path.clone()),
            None => discover_bundled_extensions_dir(),
        };
        let user_dir = if matches!(config.mode, HarnessMode::Live) {
            discover_user_extensions_dir().filter(|p| p.is_dir())
        } else {
            None
        };
        if bundled_dir.is_none() && user_dir.is_none() {
            return None;
        }
        Some((bundled_dir, user_dir))
    }

    fn build_luau_modal(&self, ext_mgr: &Arc<Mutex<ExtensionManager>>) -> LuauModalSurface {
        LuauModalSurface::new(
            Arc::clone(ext_mgr),
            self.active_modal.clone(),
            self.dispatcher.clone(),
        )
        .with_service_hub(self.hub.clone())
    }

    fn load_extensions(&self) -> Extensions {
        let Some((bundled_dir, user_dir)) = self.extension_dirs() else {
            let empty_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
                Arc::new(kylver_luau::NoopHostBridge),
                None,
                None,
            )));
            return Extensions {
                modal: Some(self.build_luau_modal(&empty_mgr)),
                ..Extensions::default()
            };
        };
        let is_live = matches!(self.config.mode, HarnessMode::Live);
        let real_bridge = Arc::new(
            RealHostBridge::new(
                self.hub.clone(),
                self.dispatcher.clone(),
                Arc::clone(&self.popups),
            )
            .with_active_modal(self.active_modal.clone())
            .with_bar_anchors(Arc::clone(&self.bar_anchors))
            .with_offline_io_sandbox(!is_live)
            .with_virtual_timers(!is_live),
        );
        let ext_mgr = Arc::new(Mutex::new(ExtensionManager::with_dirs(
            Arc::clone(&real_bridge) as Arc<dyn HostBridge>,
            bundled_dir,
            user_dir,
        )));
        real_bridge.attach_extensions(&ext_mgr);

        let (loaded, errors) = self.discover_extensions(&ext_mgr, &real_bridge);
        let composer = LuauBarExtensions::new(
            Arc::clone(&ext_mgr),
            Arc::clone(&self.bar_anchors),
            self.dispatcher.clone(),
        )
        .with_output_local_layout()
        .with_popups(Arc::clone(&self.popups))
        .with_active_modal(self.active_modal.clone());
        let overflow = composer.overflow_registry();
        let right_indicators = Some(composer.right_indicators_hook_for::<ComponentHost>());
        let status_bar = Some(self.build_luau_status_bar(composer));
        let panel = Some(
            LuauPanelSurface::new(
                Arc::clone(&ext_mgr),
                Arc::clone(&self.popups),
                Arc::clone(&self.bar_anchors),
                self.dispatcher.clone(),
            )
            .with_overflow(overflow),
        );
        let modal = Some(self.build_luau_modal(&ext_mgr));
        let hud = Some(LuauHudSurface::new(
            Arc::clone(&ext_mgr),
            self.dispatcher.clone(),
        ));
        Extensions {
            manager: Some(ext_mgr),
            bridge: Some(real_bridge),
            event_guard: None,
            loaded,
            errors,
            right_indicators,
            status_bar,
            panel,
            modal,
            hud,
        }
    }

    fn build_luau_status_bar(&self, composer: LuauBarExtensions) -> LuauStatusBar {
        let bar = LuauStatusBar::new("bar:DP-1", composer);
        let Some((width, height)) = self.config.notch else {
            return bar;
        };
        bar.with_notch(Some(NotchSpec {
            connector: "DP-1".to_owned(),
            width,
            height,
            edge: BarEdge::Top,
            notch_floor: None,
        }))
    }

    fn discover_extensions(
        &self,
        ext_mgr: &Mutex<ExtensionManager>,
        real_bridge: &RealHostBridge,
    ) -> (Vec<String>, Vec<String>) {
        let config = &self.config;
        let mut extension_load_errors = Vec::new();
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
        let mut loaded_extensions: Vec<String> = mgr
            .list_extensions()
            .into_iter()
            .filter(|ext| ext.status == kylver_luau::ExtensionStatus::Active)
            .map(|ext| ext.id)
            .collect();
        loaded_extensions.sort();
        real_bridge.refresh_modal_cache_from(&mgr);
        (loaded_extensions, extension_load_errors)
    }

    fn status_bar(&self, right_indicators: Option<RightIndicatorsHook>) -> (OutputInfo, StatusBar) {
        let config = &self.config;
        let output = OutputInfo::new(
            1,
            "DP-1",
            config.viewport_size.0,
            config.viewport_size.1,
            config.scale,
            144_000,
        );

        let mut status_bar = StatusBar::for_output(&output).with_output_local_layout(true);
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

        (output, status_bar)
    }

    fn apply_startup_actions(&self, action_loop: &mut HarnessActionLoop, extensions: &Extensions) {
        let config = &self.config;
        let extensions = extensions.manager.as_ref();
        action_loop.launcher_visible = config.show_launcher;
        action_loop.toasts_visible = config.show_toasts;
        action_loop.capture_hud_visible = config.show_capture_hud
            || matches!(config.mode, HarnessMode::Offline(FixtureProfile::Recording));

        if let Some(modal_id) = config.open_modal.as_deref() {
            let _ = action_loop.open_extension_modal(
                modal_id,
                extensions,
                &self.active_modal,
                &self.popups,
            );
        }

        if !config.trigger_events.is_empty() {
            for (topic, payload) in &config.trigger_events {
                if let Some(ext_mgr) = extensions {
                    let mut mgr = ext_mgr
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let _ = mgr.deliver_event(topic, payload.clone());
                }
            }
        }
    }

    fn mount(
        self,
        extensions: Extensions,
        action_loop: HarnessActionLoop,
        (output, status_bar): (OutputInfo, StatusBar),
    ) -> (ComponentHost, LiveTreeState) {
        let Self {
            hub,
            config,
            bar_anchors,
            popups,
            active_modal,
            dispatcher,
            wallpaper_pixels,
        } = self;
        let snap = Arc::new(hub.snapshot());
        let telemetry = Arc::new(Mutex::new(json!({})));
        let live_state = LiveTreeState {
            hub: hub.clone(),
            bar_anchors: Arc::clone(&bar_anchors),
            popups: Arc::clone(&popups),
            active_modal: active_modal.clone(),
            telemetry: Arc::clone(&telemetry),
        };
        let osd_hud = build_osd_hud(&snap, &output, &config);
        let pending_open_panel = config.open_panel.clone();
        let bar_mode = config.bar_mode;
        let component = ShellHarnessComponent {
            hub,
            config,
            bar_mode,
            status_bar,
            luau_status_bar: extensions.status_bar,
            luau_panel: extensions.panel,
            luau_modal: extensions.modal,
            luau_hud: extensions.hud,
            toasts: NotificationToastSurface::new(live_state.hub.clone())
                .with_bar_anchors(Arc::clone(&bar_anchors)),
            capture_hud: CaptureHudSurface::new(),
            osd_hud,
            start_menu: StartMenu::from_snapshot(&snap),
            extensions: extensions.manager,
            bridge: extensions.bridge,
            bar_anchors,
            popups,
            active_modal,
            action_loop,
            telemetry,
            loaded_extensions: extensions.loaded,
            extension_load_errors: extensions.errors,
            pending_open_panel,
            pending_open_panel_delay_frames: 1,
            last_seen_revision: snap.revision,
            wallpaper_pixels,
            _ext_event_guard: extensions.event_guard,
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
        (host, live_state)
    }
}

fn build_osd_hud(
    snap: &Arc<kylver_services::ShellSnapshot>,
    output: &OutputInfo,
    config: &HarnessConfig,
) -> OsdHudSurface {
    let mut osd_hud = OsdHudSurface::new_virtual();
    let init_ctx = SurfaceContext::new(
        OsdHudSurface::panel_id(),
        Arc::clone(snap),
        Some(output.clone()),
        config.viewport_size,
        config.scale,
        false,
    );
    osd_hud.on_context(&init_ctx);
    for (topic, payload) in &config.trigger_events {
        let _ = osd_hud.handle_event(topic, payload);
    }
    osd_hud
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
    if config.notch.is_some() {
        shell_cfg.bar.display_cutouts_enabled = true;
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
