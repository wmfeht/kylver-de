// SPDX-License-Identifier: MIT

use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};

use anyhow::{Context, Result, ensure};
use kylver_luau::{ExtensionManager, HostBridge, ModalCtx};
use kylver_services::ServiceHub;
use kylver_shell_core::{
    ActiveModal, ActiveModalState, BarAnchorRegistry, ComponentPanelDriver, KeyboardMode,
    LUAU_MODAL_SURFACE_ID, PanelDriver, PopupCoordinator, RealHostBridge, ShellAction,
    ShellDispatcher, SurfaceContext,
};
use kylver_shell_harness::fixtures::apply_fixture;
use kylver_shell_ui::LuauModalSurface;
use rune::KeyEvent;
use serde_json::{Value, json};

use crate::scenario::is_ordinary_modal_id;
use crate::views::ViewConfig;

pub(crate) struct ModalView {
    hub: ServiceHub,
    bridge: Arc<RealHostBridge>,
    active_modal: ActiveModalState,
    dispatcher: ShellDispatcher,
    effects_rx: mpsc::Receiver<ShellAction>,
    effects: Vec<Value>,
    ext_id: String,
    panel: ComponentPanelDriver,
    size: (f32, f32),
    scale: f32,
}

fn find_modal(mgr: &ExtensionManager, requested: &str) -> Result<(String, kylver_luau::ModalSpec)> {
    let norm = requested.trim().to_ascii_lowercase();
    let resolved = mgr.list_extensions().into_iter().find_map(|ext| {
        let spec = ext.manifest.effective_modal_spec()?;
        let id_match = ext.id.eq_ignore_ascii_case(&norm);
        let alias_match = spec
            .commands
            .iter()
            .any(|alias| alias.trim().eq_ignore_ascii_case(&norm));
        (id_match || alias_match).then_some((ext.id, spec))
    });
    resolved.with_context(|| format!("unknown modal extension `{requested}`"))
}

fn build_modal_ctx(size: (f32, f32), scale: f32, is_light: bool) -> ModalCtx {
    ModalCtx {
        monitor_name: "DP-1".to_owned(),
        monitor_width: size.0.round() as u32,
        monitor_height: size.1.round() as u32,
        scale: f64::from(scale),
        font_scale: 1.0,
        corner_radius: 12.0,
        reduce_motion: false,
        is_light,
        emoji_font: false,
        open_generation: 1,
        args: json!({}),
    }
}

fn create_extension_runtime(
    hub: &ServiceHub,
    dispatcher: &ShellDispatcher,
    active_modal: &ActiveModalState,
) -> (Arc<RealHostBridge>, Arc<Mutex<ExtensionManager>>) {
    let popups = Arc::new(Mutex::new(PopupCoordinator::new()));
    let bar_anchors = Arc::new(BarAnchorRegistry::new());
    let bridge = Arc::new(
        RealHostBridge::new(hub.clone(), dispatcher.clone(), popups)
            .with_active_modal(active_modal.clone())
            .with_bar_anchors(bar_anchors)
            .with_offline_io_sandbox(true)
            .with_virtual_timers(true),
    );
    let bundled = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extensions");
    let extensions = Arc::new(Mutex::new(ExtensionManager::with_dirs(
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Some(bundled),
        None,
    )));
    bridge.attach_extensions(&extensions);
    (bridge, extensions)
}

fn open_selected_modal(
    extensions: &Mutex<ExtensionManager>,
    active_modal: &ActiveModalState,
    modal_id: &str,
    ctx: &ModalCtx,
) -> Result<String> {
    let mut mgr = extensions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = mgr.discover_and_load();
    let (ext_id, spec) = find_modal(&mgr, modal_id)?;
    let candidate = ActiveModal {
        ext_id: ext_id.clone(),
        args: json!({}),
        monitor: Some("DP-1".to_owned()),
        spec,
    };
    ensure!(
        !candidate.is_protected() && is_ordinary_modal_id(&ext_id),
        "protected modal `{ext_id}` cannot be opened in driver views"
    );
    let _ = mgr.on_modal_open(&ext_id, json!({}), ctx);
    active_modal.set(candidate);
    Ok(ext_id)
}

impl ModalView {
    pub(crate) fn open(modal_id: &str, cfg: ViewConfig<'_>) -> Result<Self> {
        ensure!(
            is_ordinary_modal_id(modal_id),
            "protected or invalid modal `{modal_id}`"
        );
        let hub = ServiceHub::offline();
        apply_fixture(&hub, cfg.fixture, cfg.size, cfg.scale);
        if let Some(preset) = cfg.theme {
            hub.apply_theme_preset(preset)
                .map_err(|err| anyhow::anyhow!("failed to apply theme `{preset}`: {err}"))?;
        }
        let (tx, effects_rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        let active_modal = ActiveModalState::new();
        let (bridge, extensions) = create_extension_runtime(&hub, &dispatcher, &active_modal);
        let is_light = hub.snapshot_arc().theme.tokens.is_light;
        let modal_ctx = build_modal_ctx(cfg.size, cfg.scale, is_light);
        let ext_id = open_selected_modal(&extensions, &active_modal, modal_id, &modal_ctx)?;
        let surface = LuauModalSurface::new(
            Arc::clone(&extensions),
            active_modal.clone(),
            dispatcher.clone(),
        );
        let ctx = SurfaceContext::new(
            LUAU_MODAL_SURFACE_ID,
            Arc::new(hub.snapshot()),
            None,
            cfg.size,
            cfg.scale,
            true,
        );
        let mut panel = ComponentPanelDriver::new(Box::new(surface), ctx, dispatcher.clone())?;
        panel.on_keyboard_enter();
        let mut view = Self {
            hub,
            bridge,
            active_modal,
            dispatcher,
            effects_rx,
            effects: Vec::new(),
            ext_id,
            panel,
            size: cfg.size,
            scale: cfg.scale,
        };
        view.step(0, 16)?;
        Ok(view)
    }

    fn drain_effects(&mut self) {
        while let Ok(action) = self.effects_rx.try_recv() {
            if self.effects.len() >= 256 {
                self.effects.remove(0);
            }
            self.effects.push(json!(format!("{action:?}")));
        }
    }

    pub(crate) fn step(&mut self, now_ms: u64, elapsed_ms: u64) -> Result<()> {
        self.bridge.advance_virtual_timers(now_ms);
        self.drain_effects();
        let open = self.active_modal.is_open();
        self.panel.set_visible(open);
        let ctx = SurfaceContext::new(
            LUAU_MODAL_SURFACE_ID,
            Arc::new(self.hub.snapshot()),
            None,
            self.size,
            self.scale,
            open,
        );
        self.panel.on_context(&ctx);
        if let Some(commit) = self
            .panel
            .step_frame(elapsed_ms as f64 / 1000., &self.dispatcher)?
        {
            self.panel.on_frame_done(commit.slot_idx, commit.frame_seq);
        }
        Ok(())
    }

    pub(crate) fn send_key(&mut self, event: KeyEvent) -> Result<()> {
        self.panel.on_key(event, true, false, &self.dispatcher);
        self.step(0, 16)
    }

    pub(crate) fn surface(&self) -> String {
        self.ext_id.trim_start_matches("kylver.").to_owned()
    }

    pub(crate) fn is_open(&self) -> bool {
        self.active_modal.is_open()
    }

    pub(crate) fn keyboard_exclusive(&self) -> bool {
        self.panel.keyboard_mode() == KeyboardMode::Exclusive
    }

    pub(crate) fn panel(&self) -> &ComponentPanelDriver {
        &self.panel
    }

    pub(crate) fn panel_mut(&mut self) -> &mut ComponentPanelDriver {
        &mut self.panel
    }

    pub(crate) fn effects(&self) -> Vec<Value> {
        self.effects.clone()
    }

    pub(crate) fn theme_preset(&self) -> String {
        self.hub.snapshot_arc().theme.active_preset.clone()
    }

    pub(crate) fn observation(&self) -> Value {
        json!({
            "ext_id": self.ext_id,
            "open": self.is_open(),
            "exclusive": self.keyboard_exclusive(),
        })
    }
}
