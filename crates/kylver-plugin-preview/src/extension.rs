// SPDX-License-Identifier: MIT

use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};

use kylver_luau::{ExtensionManager, ExtensionStatus, HostBridge, ManifestSource};
use kylver_services::{BarBackgroundMode, ServiceHub, ShellConfig};
use kylver_shell_core::{
    ActiveModalState, BarAnchorRegistry, BarEdge, ComponentHost, ExtensionEventGuard, OutputInfo,
    PopupCoordinator, RealHostBridge, ShellAction, ShellComponent, ShellDispatcher, SurfaceContext,
    wire_service_events_to_extensions,
};
use kylver_shell_harness::action_loop::{HarnessActionLoop, PanelOpenGeometry};
use kylver_shell_harness::fixtures::{FixtureProfile, apply_fixture, build_compositor_snapshot};
use kylver_shell_ui::{
    LuauBarExtensions, LuauHudSurface, LuauModalSurface, LuauPanelSurface, RightIndicatorsHook,
    StatusBar,
};
use rune::{Cx, El, KeyEvent, Tx, el};
use serde_json::{Value, json};

use crate::chrome::classify_luau_error;
use crate::overlay::{PreviewOverlay, apply_overlay_to_hub};
use crate::state::{DiagnosticReport, PreviewUiState};

const PREVIEW_OUTPUT_NAME: &str = "DP-1";
const PREVIEW_OUTPUT_ID: u32 = 1;
const PREVIEW_REFRESH_MHZ: u32 = 144_000;

struct DummyComponent;

impl ShellComponent for DummyComponent {
    fn spec(&self) -> kylver_shell_core::SurfaceSpec {
        kylver_shell_core::SurfaceSpec {
            panel_id: "plugin-preview".to_owned(),
            role: kylver_shell_core::PanelRole::Hud,
            layer: kylver_shell_core::SurfaceLayer::Overlay,
            placement: kylver_shell_core::SurfacePlacement::FullScreen,
            exclusive_zone: None,
            keyboard_mode: kylver_shell_core::KeyboardMode::OnDemand,
            initially_visible: true,
            glass_blur_px: 0,
            glass_opacity_u8: 255,
        }
    }

    fn view(&self, _ctx: &SurfaceContext, _cx: &mut Cx<ComponentHost>) -> El {
        el()
    }
}

pub struct ExtensionPreviewHost {
    plugin_dir: PathBuf,
    ext_id: String,
    pub hub: ServiceHub,
    pub dispatcher: ShellDispatcher,
    pub dummy_host: ComponentHost,
    pub bar_anchors: Arc<BarAnchorRegistry>,
    pub popups: Arc<Mutex<PopupCoordinator>>,
    pub active_modal: ActiveModalState,
    pub extensions: Arc<Mutex<ExtensionManager>>,
    pub bridge: Arc<RealHostBridge>,
    pub status_bar: StatusBar,
    pub luau_panel: LuauPanelSurface,
    pub luau_modal: LuauModalSurface,
    pub luau_hud: LuauHudSurface,
    pub action_loop: HarnessActionLoop,
    _event_guard: ExtensionEventGuard,
    viewport_size: (f32, f32),
    scale: f32,
    pending_panel_open: bool,
    pending_panel_delay_frames: u8,
    last_diagnostic: Option<DiagnosticReport>,
    overlay_diagnostic: Option<DiagnosticReport>,
    overlay_parse_diagnostic: Option<DiagnosticReport>,
    load_diagnostic: Option<DiagnosticReport>,
    last_seen_revision: u64,
    overlay: Option<PreviewOverlay>,
    reloads: u64,
}

impl ExtensionPreviewHost {
    #[must_use]
    pub fn new(
        plugin_dir: PathBuf,
        ext_id: String,
        ui: &PreviewUiState,
        viewport_size: (f32, f32),
        overlay: Option<PreviewOverlay>,
    ) -> Self {
        let hub = ServiceHub::offline();
        apply_fixture(&hub, ui.fixture, viewport_size, ui.scale);
        apply_bar_config(&hub, ui.edge, ui.floating, ui.bar_background, ui.bar_scale);
        apply_theme(&hub, ui.active_preset(), ui.tone);
        let initial_overlay_diag = overlay.as_ref().and_then(|ov| {
            apply_overlay_to_hub(&hub, ov)
                .err()
                .map(|err| overlay_error_report(err.to_string(), 0))
        });

        let initial_comp = build_compositor_snapshot(ui.fixture, viewport_size, ui.scale);
        let (action_tx, action_rx) = mpsc::channel::<ShellAction>();
        let dispatcher = ShellDispatcher::from_mpsc(action_tx);
        let bar_anchors = Arc::new(BarAnchorRegistry::new());
        let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
        let active_modal = ActiveModalState::new();

        let bridge = Arc::new(
            RealHostBridge::new(hub.clone(), dispatcher.clone(), Arc::clone(&popups))
                .with_active_modal(active_modal.clone())
                .with_bar_anchors(Arc::clone(&bar_anchors))
                .with_offline_io_sandbox(true)
                .with_virtual_timers(true)
                .with_xdg_paths(sandbox_xdg_paths()),
        );
        let extensions = Arc::new(Mutex::new(ExtensionManager::with_dirs(
            Arc::clone(&bridge) as Arc<dyn HostBridge>,
            None,
            None,
        )));
        bridge.attach_extensions(&extensions);

        let composer = LuauBarExtensions::new(
            Arc::clone(&extensions),
            Arc::clone(&bar_anchors),
            dispatcher.clone(),
        )
        .with_output_local_layout()
        .with_popups(Arc::clone(&popups))
        .with_active_modal(active_modal.clone());
        let overflow = composer.overflow_registry();
        let right_hook: RightIndicatorsHook = composer.right_indicators_hook_for::<ComponentHost>();

        let output = make_output(viewport_size, ui.scale);
        let status_bar = StatusBar::for_output(&output)
            .with_output_local_layout(true)
            .with_right_indicators(right_hook);
        let luau_panel = LuauPanelSurface::new(
            Arc::clone(&extensions),
            Arc::clone(&popups),
            Arc::clone(&bar_anchors),
            dispatcher.clone(),
        )
        .with_overflow(overflow);
        let luau_modal = LuauModalSurface::new(
            Arc::clone(&extensions),
            active_modal.clone(),
            dispatcher.clone(),
        )
        .with_service_hub(hub.clone());
        let luau_hud = LuauHudSurface::new(Arc::clone(&extensions), dispatcher.clone());
        let event_guard =
            wire_service_events_to_extensions(&hub, Arc::clone(&extensions), dispatcher.clone());

        let snap = Arc::new(hub.snapshot());
        let last_seen_revision = snap.revision;
        let ctx = SurfaceContext::new(
            "plugin-preview",
            snap,
            Some(output),
            viewport_size,
            ui.scale,
            true,
        );
        let dummy_host = ComponentHost::new(Box::new(DummyComponent), ctx, dispatcher.clone());
        let action_loop = HarnessActionLoop::new(action_rx, Some(initial_comp));

        let mut host = Self {
            plugin_dir,
            ext_id,
            hub,
            dispatcher,
            dummy_host,
            bar_anchors,
            popups,
            active_modal,
            extensions,
            bridge,
            status_bar,
            luau_panel,
            luau_modal,
            luau_hud,
            action_loop,
            _event_guard: event_guard,
            viewport_size,
            scale: ui.scale,
            pending_panel_open: false,
            pending_panel_delay_frames: 0,
            last_diagnostic: initial_overlay_diag.clone(),
            overlay_diagnostic: initial_overlay_diag,
            overlay_parse_diagnostic: None,
            load_diagnostic: None,
            last_seen_revision,
            overlay,
            reloads: 0,
        };
        let _ = host.reload_extension(false);
        host
    }

    pub fn set_overlay(&mut self, overlay: Option<PreviewOverlay>) {
        self.overlay = overlay;
    }

    pub fn set_overlay_parse_diagnostic(&mut self, diagnostic: Option<DiagnosticReport>) {
        self.overlay_parse_diagnostic = diagnostic;
        self.last_diagnostic = self.effective_diagnostic();
    }

    pub fn apply_fixture_and_overlay(
        &mut self,
        profile: FixtureProfile,
        ui: &PreviewUiState,
    ) -> Option<DiagnosticReport> {
        apply_fixture(&self.hub, profile, self.viewport_size, self.scale);
        apply_bar_config(
            &self.hub,
            ui.edge,
            ui.floating,
            ui.bar_background,
            ui.bar_scale,
        );
        apply_theme(&self.hub, ui.active_preset(), ui.tone);
        let diag = self.overlay.as_ref().and_then(|ov| {
            apply_overlay_to_hub(&self.hub, ov)
                .err()
                .map(|err| overlay_error_report(err.to_string(), self.reloads))
        });
        self.overlay_diagnostic = diag.clone();
        let comp = build_compositor_snapshot(profile, self.viewport_size, self.scale);
        self.action_loop.set_compositor_state(comp);
        self.sync_context();
        let effective = self.effective_diagnostic();
        self.last_diagnostic = effective.clone();
        effective
    }

    pub fn apply_theme(&mut self, preset: &str, tone: kylver_tokens::ThemeTone) {
        apply_theme(&self.hub, preset, tone);
        self.sync_context();
    }

    pub fn apply_bar_config(
        &mut self,
        edge: BarEdge,
        floating: bool,
        background: BarBackgroundMode,
        bar_scale: f32,
    ) {
        apply_bar_config(&self.hub, edge, floating, background, bar_scale);
        self.sync_context();
    }

    pub fn set_viewport(&mut self, viewport_size: (f32, f32), scale: f32) {
        self.viewport_size = viewport_size;
        self.scale = scale;
        self.sync_context();
    }

    pub fn reload_extension(&mut self, is_reload: bool) -> (Option<DiagnosticReport>, String) {
        if is_reload {
            self.reloads = self.reloads.saturating_add(1);
        }
        let prev_ext_id = self.ext_id.clone();
        let load_res = {
            let mut mgr = self
                .extensions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let res = mgr.load_extension_dir(&self.plugin_dir, ManifestSource::User);
            if let Ok(ref loaded_id) = res {
                if loaded_id != &prev_ext_id {
                    let _ = mgr.unload_extension(&prev_ext_id);
                }
                self.ext_id = loaded_id.clone();
            }
            self.bridge.refresh_modal_cache_from(&mgr);
            res
        };

        match load_res {
            Ok(id) => {
                self.load_diagnostic = None;
                let diag = self.effective_diagnostic();
                self.last_diagnostic = diag.clone();
                let status = if let Some(ref d) = diag {
                    format!("Loaded {id} with warning: {}", d.kind)
                } else if is_reload {
                    format!("Reloaded {id}")
                } else {
                    format!("Loaded {id}")
                };
                (diag, status)
            }
            Err(err) => {
                let message = err.to_string();
                let diag = DiagnosticReport {
                    kind: classify_luau_error(&message),
                    message,
                    detail: None,
                    last_render_us: None,
                    reloads: self.reloads,
                    timeouts: u64::from(err.to_string().to_ascii_lowercase().contains("budget")),
                    stale: false,
                };
                self.load_diagnostic = Some(diag.clone());
                self.last_diagnostic = Some(diag.clone());
                let status = format!("Reload error: {}", diag.kind);
                (Some(diag), status)
            }
        }
    }

    pub fn set_panel_open(&mut self, open: bool, ui: &PreviewUiState) {
        if open {
            self.pending_panel_open = true;
            self.pending_panel_delay_frames = 1;
            let bar_thickness = 32.0 * ui.bar_scale;
            self.action_loop.open_extension_panel(
                &self.ext_id,
                PanelOpenGeometry {
                    output_size: self.viewport_size,
                    bar_edge: ui.edge,
                    bar_thickness,
                    floating: ui.floating,
                },
                &self.bar_anchors,
                &self.popups,
            );
        } else {
            self.pending_panel_open = false;
            self.popups
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .dismiss();
            self.action_loop.panel_visible = false;
        }
        self.sync_context();
    }

    pub fn set_modal_open(&mut self, open: bool) -> bool {
        if open {
            let opened = self.action_loop.open_extension_modal(
                &self.ext_id,
                Some(&self.extensions),
                &self.active_modal,
                &self.popups,
            );
            self.sync_context();
            opened
        } else {
            self.active_modal.clear();
            self.action_loop.modal_visible = false;
            self.sync_context();
            true
        }
    }

    pub fn deliver_event(&mut self, topic: &str, payload: Value) -> Vec<String> {
        let mut mgr = self
            .extensions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let notified = mgr.deliver_event(topic, payload);
        drop(mgr);
        self.last_diagnostic = self.effective_diagnostic();
        notified
    }

    pub fn poll_tick(
        &mut self,
        t_secs: f64,
        ui: &PreviewUiState,
    ) -> (bool, Option<DiagnosticReport>) {
        let elapsed_ms = if t_secs.is_finite() && t_secs > 0.0 {
            (t_secs * 1000.0).round() as u64
        } else {
            0
        };
        let mut changed = self.bridge.advance_virtual_timers(elapsed_ms) > 0;
        changed |= self.action_loop.drain(
            &self.hub,
            Some(&self.extensions),
            &self.popups,
            &self.active_modal,
            &self.dispatcher,
        );

        if self.pending_panel_open {
            if self.pending_panel_delay_frames > 0 {
                self.pending_panel_delay_frames -= 1;
                changed = true;
            } else {
                self.pending_panel_open = false;
                let spec = self.bar_anchors.luau_panel_spec(
                    &self.ext_id,
                    &self.hub.snapshot(),
                    (Some(PREVIEW_OUTPUT_NAME), self.viewport_size),
                );
                let mut guard = self
                    .popups
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let _ = guard.request_popout(
                    kylver_shell_core::PopoutKind::Card(spec),
                    false,
                    std::time::Instant::now(),
                );
                drop(guard);
                self.action_loop.panel_visible = true;
                changed = true;
            }
        }

        self.hub.sync_service_snapshots();
        let _ = ui;
        let latest_rev = self.hub.snapshot().revision;
        if latest_rev != self.last_seen_revision {
            self.last_seen_revision = latest_rev;
            changed = true;
        }
        self.sync_context();
        let next_diag = self.effective_diagnostic();
        let diag_changed = next_diag != self.last_diagnostic;
        if diag_changed {
            self.last_diagnostic = next_diag.clone();
            changed = true;
        }
        (changed, next_diag)
    }

    fn effective_diagnostic(&self) -> Option<DiagnosticReport> {
        self.load_diagnostic
            .clone()
            .or_else(|| self.read_runtime_diagnostic())
            .or_else(|| self.overlay_parse_diagnostic.clone())
            .or_else(|| self.overlay_diagnostic.clone())
    }

    pub fn on_key(&mut self, key: &KeyEvent, tx: &mut Tx) -> bool {
        if self.active_modal.is_open() {
            return self
                .luau_modal
                .on_key(&self.dummy_host.ctx, key, tx, &self.dispatcher);
        }
        let has_popout = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_popout_owner()
            .is_some();
        if has_popout {
            return self
                .luau_panel
                .on_key(&self.dummy_host.ctx, key, tx, &self.dispatcher);
        }
        false
    }

    #[must_use]
    pub fn read_runtime_diagnostic(&self) -> Option<DiagnosticReport> {
        let mgr = self
            .extensions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let summary = mgr
            .list_extensions()
            .into_iter()
            .find(|s| s.id == self.ext_id)?;
        match summary.status {
            ExtensionStatus::Error { message, traceback } => Some(DiagnosticReport {
                kind: classify_luau_error(&message),
                message,
                detail: (!traceback.trim().is_empty()).then_some(traceback),
                last_render_us: Some(summary.diagnostics.last_render_us),
                reloads: summary.diagnostics.reloads.max(self.reloads),
                timeouts: summary.diagnostics.timeouts,
                stale: summary.diagnostics.stale,
            }),
            _ => summary.diagnostics.last_error.map(|msg| DiagnosticReport {
                kind: classify_luau_error(&msg),
                message: msg,
                detail: None,
                last_render_us: Some(summary.diagnostics.last_render_us),
                reloads: summary.diagnostics.reloads.max(self.reloads),
                timeouts: summary.diagnostics.timeouts,
                stale: summary.diagnostics.stale,
            }),
        }
    }

    #[must_use]
    pub fn diagnostic(&self) -> Option<&DiagnosticReport> {
        self.last_diagnostic.as_ref()
    }

    #[must_use]
    pub fn ext_id(&self) -> &str {
        &self.ext_id
    }

    #[must_use]
    pub fn effective_surface_ctx(&self, canvas_size: (f32, f32)) -> SurfaceContext {
        let snap = Arc::new(self.hub.snapshot());
        let output = make_output(canvas_size, self.scale);
        let mut ctx = SurfaceContext::new(
            "plugin-preview",
            snap,
            Some(output),
            canvas_size,
            self.scale,
            true,
        );
        ctx.active_popout_owner = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_popout_owner()
            .map(str::to_owned);
        ctx
    }

    pub fn sync_context(&mut self) {
        let snap = Arc::new(self.hub.snapshot());
        self.dummy_host.ctx.snapshot = snap;
        self.dummy_host.ctx.logical_size = self.viewport_size;
        self.dummy_host.ctx.scale = self.scale;
        self.dummy_host.ctx.output = Some(make_output(self.viewport_size, self.scale));
        self.dummy_host.ctx.active_popout_owner = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_popout_owner()
            .map(str::to_owned);
    }

    #[must_use]
    pub fn telemetry_json(&self) -> Value {
        let snap = self.hub.snapshot();
        let active_popout = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_popout_owner()
            .map(str::to_owned);
        let active_modal = self.active_modal.get().map(|m| m.ext_id);
        let diagnostics = self
            .extensions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .diagnostics_live(&self.ext_id);

        json!({
            "extension_id": self.ext_id,
            "bar_edge": format!("{:?}", snap.config.bar.position),
            "floating": snap.config.bar.floating,
            "bar_background": format!("{:?}", snap.config.bar.background),
            "bar_scale": snap.config.bar.bar_height_scale,
            "active_popout": active_popout,
            "active_modal": active_modal,
            "diagnostics": diagnostics,
            "error": self.last_diagnostic.as_ref().map(|d| json!({
                "kind": d.kind,
                "message": d.message,
                "detail": d.detail,
            })),
        })
    }
}

fn make_output(size: (f32, f32), scale: f32) -> OutputInfo {
    OutputInfo::new(
        PREVIEW_OUTPUT_ID,
        PREVIEW_OUTPUT_NAME,
        size.0,
        size.1,
        scale,
        PREVIEW_REFRESH_MHZ,
    )
}

fn apply_bar_config(
    hub: &ServiceHub,
    edge: BarEdge,
    floating: bool,
    background: BarBackgroundMode,
    bar_scale: f32,
) {
    let current = hub.snapshot().config;
    let mut cfg: ShellConfig = current.clone();
    cfg.bar.position = edge;
    cfg.bar.floating = floating;
    cfg.bar.background = background;
    cfg.bar.bar_height_scale = bar_scale;
    cfg.bar = cfg.bar.normalized();
    if cfg != current {
        hub.set_config(cfg);
    }
}

fn sandbox_xdg_paths() -> kylver_luau::XdgPaths {
    kylver_luau::XdgPaths {
        home: "/nonexistent/kylver-preview".to_owned(),
        config_home: "/nonexistent/kylver-preview/.config".to_owned(),
        state_home: "/nonexistent/kylver-preview/.local/state".to_owned(),
        cache_home: "/nonexistent/kylver-preview/.cache".to_owned(),
        data_home: "/nonexistent/kylver-preview/.local/share".to_owned(),
        runtime_dir: None,
    }
}

fn overlay_error_report(message: String, reloads: u64) -> DiagnosticReport {
    DiagnosticReport {
        kind: "Overlay error",
        message,
        detail: None,
        last_render_us: None,
        reloads,
        timeouts: 0,
        stale: false,
    }
}

fn apply_theme(hub: &ServiceHub, preset: &str, tone: kylver_tokens::ThemeTone) {
    if let Err(err) = hub.apply_theme_preset(preset) {
        tracing::warn!(preset, error = %err, "failed to apply preview theme preset");
    }
    if tone != kylver_tokens::ThemeTone::Default {
        let base = hub.snapshot().theme.tokens;
        let toned = base.with_tone(tone);
        hub.patch_snapshot_slices(|s| {
            s.theme.tokens = toned;
            s.theme.revision = s.theme.revision.saturating_add(1);
            vec![kylver_services::ServiceSlice::Theme]
        });
    }
}
