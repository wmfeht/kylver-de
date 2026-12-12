use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kylver_luau::{
    ExtensionManager, ExtensionStatus, HostBridge, HostResult, ModalCtx, MonitorCtx, OverlayCtx,
    PanelCtx, ServiceDomain, UiCommand,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const EXT_IDS: [&str; 12] = [
    "kylver.audio",
    "kylver.capture",
    "kylver.clock",
    "kylver.monitor",
    "kylver.network",
    "kylver.notifications",
    "kylver.osd",
    "kylver.perf",
    "kylver.power",
    "kylver.tray",
    "kylver.wallpaper-picker",
    "kylver.workspaces",
];

struct MockBridge;

impl HostBridge for MockBridge {
    fn service_call(
        &self,
        _ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        _params: Value,
    ) -> HostResult<Value> {
        let val = match (domain, method) {
            (ServiceDomain::Compositor, _) => json!({
                "active_workspace": 1,
                "active_layout": "kylver.scroll",
                "available_layouts": ["kylver.master", "kylver.dwindle", "kylver.scroll"],
                "focused_window_id": 1,
                "workspaces": [
                    {"id": 1, "name": "1", "layout_id": "kylver.scroll", "window_count": 2, "active": true, "urgent": false},
                    {"id": 2, "name": "2", "layout_id": "kylver.master", "window_count": 0, "active": false, "urgent": false}
                ],
                "windows": [],
                "outputs": [{
                    "name": "DP-1", "width": 1920, "height": 1080, "refresh_mhz": 60000,
                    "scale_120": 120, "focused": true, "x": 0, "y": 0, "transform": 0,
                    "available_modes": [{"width": 1920, "height": 1080, "refresh_mhz": 60000}]
                }],
                "compositor_fps": 60,
                "compositor_cpu_tenths": 15
            }),
            (ServiceDomain::Clock, _) => json!({
                "time_short": "12:00", "time_seconds": "12:00:00",
                "date_short": "Fri Dec 12", "date_iso": "2026-12-12"
            }),
            (ServiceDomain::PipeWire, _) => json!({
                "available": true, "default_sink_id": 1, "default_source_id": 2,
                "sinks": [{"id": 1, "name": "s1", "description": "Speakers", "volume": 0.5, "volume_pct": 50, "muted": false, "is_default": true, "state": "running"}],
                "sources": [{"id": 2, "name": "m1", "description": "Mic", "volume": 0.5, "volume_pct": 50, "muted": false, "is_default": true, "state": "idle"}],
                "streams": [], "nodes": [], "active_playback_apps": []
            }),
            (ServiceDomain::Network, "wifi_list") => json!([]),
            (ServiceDomain::Network, _) => json!({
                "available": true, "wireless_enabled": true, "connected": true,
                "ssid": "TestNet", "strength": 80, "access_points": [], "stats": {}
            }),
            (ServiceDomain::Power, _) => json!({
                "available": true, "on_battery": false, "percentage": 95,
                "active_profile": "balanced", "profiles": ["power-saver", "balanced", "performance"],
                "charge_limit_enabled": false, "charge_limit_percent": 80
            }),
            (ServiceDomain::Notifications, _) => json!({
                "dnd": false, "unread_count": 1, "active_toasts": [], "history": []
            }),
            (ServiceDomain::Tray, "items") => json!([]),
            (ServiceDomain::Capture, _) => json!({
                "recording": false, "elapsed_secs": 0, "outputs": ["DP-1"]
            }),
            (ServiceDomain::Theme, _) => json!({
                "active_preset": "kylver-dark", "wallpapers": [], "current_wallpaper": null
            }),
            _ => json!({}),
        };
        Ok(val)
    }

    fn ui_command(&self, _ext_id: &str, _command: UiCommand) -> HostResult<Value> {
        Ok(json!({ "ok": true }))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ExtAction {
    RenderBar(String),
    RenderPanel(String),
    RenderHud(String),
    OpenModal(String),
    RenderModal(String),
    KeyModal { id: String, key: String },
    CloseModal(String),
    DeliverEvent { topic: String },
    TickTimers(u64),
    SetEnabled { id: String, enabled: bool },
    Reload(String),
    ConfigChanged(String),
}

pub struct ExtApp {
    pub mgr: ExtensionManager,
    pub now: Instant,
    pub err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ExtSnap {
    pub active_count: usize,
    pub disabled_count: usize,
    pub failed_count: usize,
}

pub struct ExtHost;

impl Host for ExtHost {
    type App = ExtApp;
    type Action = ExtAction;
    type Reply = ();
    type Snap = ExtSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<ExtApp, Failure> {
        let ext_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("extensions");
        let mut mgr = ExtensionManager::with_dirs(Arc::new(MockBridge), Some(ext_dir), None)
            .with_interrupt_budget(Duration::from_secs(2));
        let errs = mgr.discover_and_load();
        if !errs.is_empty() {
            return Err(Failure::assert(
                "extensions-discover-load",
                format!("discover_and_load errors: {errs:?}"),
            ));
        }
        Ok(ExtApp {
            mgr,
            now: Instant::now(),
            err: None,
        })
    }

    fn act(&self, app: &mut ExtApp, action: ExtAction, _ctx: &HostCtx) -> Result<(), Failure> {
        app.err = None;
        let mon_ctx = MonitorCtx::default();
        let panel_ctx = PanelCtx::default();
        let overlay_ctx = OverlayCtx::default();
        let modal_ctx = ModalCtx::default();

        match action {
            ExtAction::RenderBar(id) => {
                let was_disabled = matches!(
                    app.mgr.extension_status(&id),
                    Some(ExtensionStatus::Disabled)
                );
                let node = app.mgr.render_bar(&id, &mon_ctx);
                if was_disabled && node.is_some() {
                    app.err = Some((
                        "disabled-ext-renders-bar".to_owned(),
                        format!("disabled extension {id} rendered bar node"),
                    ));
                }
            }
            ExtAction::RenderPanel(id) => {
                let was_disabled = matches!(
                    app.mgr.extension_status(&id),
                    Some(ExtensionStatus::Disabled)
                );
                let node = app.mgr.render_panel(&id, &panel_ctx);
                if was_disabled && node.is_some() {
                    app.err = Some((
                        "disabled-ext-renders-panel".to_owned(),
                        format!("disabled extension {id} rendered panel node"),
                    ));
                }
            }
            ExtAction::RenderHud(id) => {
                let _ = app.mgr.render_hud(&id, &overlay_ctx);
            }
            ExtAction::OpenModal(id) => {
                let _ = app.mgr.on_modal_open(&id, json!({}), &modal_ctx);
            }
            ExtAction::RenderModal(id) => {
                let was_disabled = matches!(
                    app.mgr.extension_status(&id),
                    Some(ExtensionStatus::Disabled)
                );
                let node = app.mgr.render_modal(&id, &modal_ctx);
                if was_disabled && node.is_some() {
                    app.err = Some((
                        "disabled-ext-renders-modal".to_owned(),
                        format!("disabled extension {id} rendered modal node"),
                    ));
                }
            }
            ExtAction::KeyModal { id, key } => {
                let _ = app
                    .mgr
                    .on_modal_key(&id, json!({ "key": key, "ctrl": false, "shift": false }));
            }
            ExtAction::CloseModal(id) => {
                app.mgr.on_modal_close(&id, "escape");
            }
            ExtAction::DeliverEvent { topic } => {
                let _ = app.mgr.deliver_event(&topic, json!({ "value": 50 }));
            }
            ExtAction::TickTimers(ms) => {
                app.now += Duration::from_millis(ms);
                let _ = app.mgr.tick_timers(app.now);
            }
            ExtAction::SetEnabled { id, enabled } => {
                if let Err(e) = app.mgr.set_enabled(&id, enabled) {
                    app.err = Some((
                        "set-enabled-error".to_owned(),
                        format!("set_enabled({id}, {enabled}) failed: {e}"),
                    ));
                }
            }
            ExtAction::Reload(id) => {
                let was_disabled = matches!(
                    app.mgr.extension_status(&id),
                    Some(ExtensionStatus::Disabled)
                );
                if let Err(e) = app.mgr.reload_extension(&id) {
                    app.err = Some((
                        "reload-ext-error".to_owned(),
                        format!("reload_extension({id}) failed: {e}"),
                    ));
                } else if was_disabled
                    && !matches!(
                        app.mgr.extension_status(&id),
                        Some(ExtensionStatus::Disabled)
                    )
                {
                    return Err(Failure::assert(
                        "reload-preserves-disabled",
                        format!(
                            "reloading disabled extension {id:?} changed status to {:?}",
                            app.mgr.extension_status(&id)
                        ),
                    ));
                }
            }
            ExtAction::ConfigChanged(id) => {
                let _ = app.mgr.on_config_changed(&id, json!({}));
            }
        }
        Ok(())
    }

    fn observe(&self, app: &ExtApp, _ctx: &HostCtx) -> Option<ExtSnap> {
        let mut active_count = 0;
        let mut disabled_count = 0;
        let mut failed_count = 0;
        for s in app.mgr.list_extensions() {
            match s.status {
                ExtensionStatus::Active => active_count += 1,
                ExtensionStatus::Disabled => disabled_count += 1,
                ExtensionStatus::Error { .. } => failed_count += 1,
            }
        }
        Some(ExtSnap {
            active_count,
            disabled_count,
            failed_count,
        })
    }
}

pub struct LuauExtensionsTest;

impl Test for LuauExtensionsTest {
    type State = ();
    type Action = ExtAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "luau-extensions".to_owned(),
            description: Some("ExtensionManager lifecycle, enable/disable, reload, and rendering across all 12 bundled Luau extensions".to_owned()),
            max_steps: Some(15),
            bug: None,
            services: None,
            hosts: vec!["ext".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("ext", ExtHost)
    }

    fn state(&self) -> () {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<ExtAction>> {
        let mut out = vec![
            Choice::exact(ExtAction::DeliverEvent {
                topic: "compositor.changed".to_owned(),
            }),
            Choice::exact(ExtAction::DeliverEvent {
                topic: "audio.changed".to_owned(),
            }),
            Choice::exact(ExtAction::DeliverEvent {
                topic: "osd.show".to_owned(),
            }),
            Choice::exact(ExtAction::TickTimers(1500)),
            Choice::exact(ExtAction::OpenModal("kylver.wallpaper-picker".to_owned())),
            Choice::exact(ExtAction::RenderModal("kylver.wallpaper-picker".to_owned())),
            Choice::exact(ExtAction::KeyModal {
                id: "kylver.wallpaper-picker".to_owned(),
                key: "Right".to_owned(),
            }),
            Choice::exact(ExtAction::CloseModal("kylver.wallpaper-picker".to_owned())),
            Choice::exact(ExtAction::RenderHud("kylver.osd".to_owned())),
            Choice::exact(ExtAction::RenderHud("kylver.capture".to_owned())),
        ];
        for id in EXT_IDS {
            out.push(Choice::exact(ExtAction::RenderBar(id.to_owned())));
            out.push(Choice::exact(ExtAction::RenderPanel(id.to_owned())));
            out.push(Choice::exact(ExtAction::SetEnabled {
                id: id.to_owned(),
                enabled: false,
            }));
            out.push(Choice::exact(ExtAction::SetEnabled {
                id: id.to_owned(),
                enabled: true,
            }));
            out.push(Choice::exact(ExtAction::Reload(id.to_owned())));
            out.push(Choice::exact(ExtAction::ConfigChanged(id.to_owned())));
        }
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: ExtAction) -> Result<(), Failure> {
        w.send("ext", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<ExtApp>("ext");
        if let Some((ref name, ref msg)) = app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }
        for summary in app.mgr.list_extensions() {
            if let ExtensionStatus::Error { message, .. } = summary.status {
                return Err(Failure::assert(
                    "extension-no-failure",
                    format!("extension {} entered Error state: {message}", summary.id),
                ));
            }
            if let Some(diag) = app.mgr.diagnostics(&summary.id)
                && diag.errors > 0
            {
                return Err(Failure::assert(
                    "extension-zero-runtime-errors",
                    format!("extension {} recorded {} errors", summary.id, diag.errors),
                ));
            }
        }
        Ok(())
    }
}
