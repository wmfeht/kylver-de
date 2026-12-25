// SPDX-License-Identifier: MIT

use std::os::fd::BorrowedFd;

use super::*;
use kylver_protocol::{
    ipc::broker::panel::PanelTree,
    shm_ring::{FrameCommitMeta, RingLayout},
};
use kylver_shell_core::{
    ComponentPanelDriver, OfflineExtensionEvents, PanelDriver, ShellComponent,
};

pub struct OfflinePanels {
    setup: HostSetup,
    events: OfflineExtensionEvents,
    extensions: Extensions,
    actions: HarnessActionLoop,
    pub bar: ComponentPanelDriver,
    pub popup: ComponentPanelDriver,
    pub bar_origin: [f32; 2],
}

impl OfflinePanels {
    pub fn new(config: HarnessConfig) -> Result<Self> {
        anyhow::ensure!(
            matches!(config.mode, HarnessMode::Offline(_)),
            "expected offline fixture"
        );
        let (setup, mut extensions, actions) = prepare(config, ServiceHub::offline())?;
        let bar = extensions.status_bar.take().context("missing Luau bar")?;
        let popup = extensions.panel.take().context("missing Luau popup")?;
        let (output, _) = setup.status_bar(None);
        let size = setup.config.viewport_size;
        let snapshot = Arc::new(setup.hub.snapshot());
        let mut ctx = SurfaceContext::new(
            bar.spec().panel_id,
            snapshot,
            Some(output),
            size,
            setup.config.scale,
            true,
        );
        let floating = ctx.snapshot.config.bar.floating;
        let rect = bar
            .desired_geometry(&ctx, size, floating)
            .unwrap_or_else(|| bar.spec().resolve_geometry(size, floating));
        setup.bar_anchors.set_bar_zone(
            "DP-1",
            bar.desired_exclusive_zone(&ctx, true, floating).flatten(),
        );
        ctx.logical_size = (rect.width, rect.height);
        let bar = ComponentPanelDriver::new(Box::new(bar), ctx.clone(), setup.dispatcher.clone())?;
        ctx.logical_size = size;
        ctx.panel_id = popup.spec().panel_id;
        ctx.visible = false;
        let popup = ComponentPanelDriver::new(Box::new(popup), ctx, setup.dispatcher.clone())?;
        Ok(Self {
            events: OfflineExtensionEvents::new(&setup.hub.snapshot_arc()),
            setup,
            extensions,
            actions,
            bar,
            popup,
            bar_origin: [rect.x, rect.y],
        })
    }

    pub fn hub(&self) -> &ServiceHub {
        &self.setup.hub
    }

    pub fn effects(&self) -> Vec<serde_json::Value> {
        self.actions.recorded_actions_json()
    }

    pub fn popup_owner(&self) -> Option<String> {
        self.setup
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_popout_owner()
            .map(str::to_owned)
    }

    pub fn observe_bar_frame(
        &mut self,
        wl_surface_id: u32,
        elapsed_ms: u64,
        commit: impl FnOnce(FrameCommitMeta, &RingLayout, Option<BorrowedFd<'_>>),
    ) -> Result<PanelTree> {
        let bar = &mut self.bar;
        bar.observe_next_frame(wl_surface_id);
        let frame = bar
            .step_frame(elapsed_ms as f64 / 1000., &self.setup.dispatcher)?
            .context("missing requested bar frame")?;
        let replacement = bar.take_ring_reattach().then(|| bar.ring_fd());
        commit(frame, bar.cpu_runtime().ring_layout(), replacement);
        bar.on_frame_done(frame.slot_idx, frame.frame_seq);
        bar.panel_tree(wl_surface_id, frame.frame_seq)
            .cloned()
            .context("missing bar observation")
    }

    pub fn step(&mut self, now_ms: u64, elapsed_ms: u64) -> Result<()> {
        let setup = &self.setup;
        if let Some(bridge) = &self.extensions.bridge {
            bridge.advance_virtual_timers(now_ms);
        }
        self.actions.drain(
            &setup.hub,
            self.extensions.manager.as_ref(),
            &setup.popups,
            &setup.active_modal,
            &setup.dispatcher,
        );
        setup.hub.sync_service_snapshots();
        // Complete service callbacks before rendering the corresponding virtual frame.
        if let Some(manager) = &self.extensions.manager {
            self.events
                .sync(manager, &setup.hub.snapshot_arc(), &setup.dispatcher);
        }
        anyhow::ensure!(!setup.active_modal.is_open(), "modal blocks input");
        let owner = self.popup_owner();
        self.popup.set_visible(owner.is_some());
        let snapshot = Arc::new(setup.hub.snapshot());
        for panel in [&mut self.bar, &mut self.popup] {
            if !panel.is_visible() {
                continue;
            }
            let mut ctx = panel.cpu_runtime().runtime().state.ctx.clone();
            ctx.snapshot = Arc::clone(&snapshot);
            ctx.active_popout_owner.clone_from(&owner);
            ctx.visible = true;
            panel.on_context(&ctx);
            if let Some(frame) = panel.step_frame(elapsed_ms as f64 / 1000., &setup.dispatcher)? {
                panel.on_frame_done(frame.slot_idx, frame.frame_seq);
            }
        }
        Ok(())
    }
}
