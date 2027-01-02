// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::{
    CompositorSnapshot, CursorSnapshot, InputSnapshot, KeybindSummary, OverviewSnapshot,
    WindowSummary,
};

use crate::shell_supervisor::{ShellOwnershipMode, SupervisorStatus};

use super::{KylverState, managed_window_metadata, scene::logical_bounds};

impl KylverState {
    fn build_overview_snapshot(&self) -> Option<OverviewSnapshot> {
        if !self.core.is_overview_active() {
            return None;
        }
        let ov = self.core.overview();
        let ghost_app_ids: Vec<String> = ov
            .filtered_items
            .iter()
            .filter_map(|item| item.ghost_app_id().map(str::to_owned))
            .collect();
        let selected_ghost_app_id = ov
            .selected_item
            .as_ref()
            .and_then(|item| item.ghost_app_id().map(str::to_owned));
        Some(OverviewSnapshot {
            active: ov.active,
            workspace: ov.workspace,
            selected_window_id: ov.selected.map(|id| id.0),
            window_ids: ov.items.iter().map(|id| id.0).collect(),
            filter_query: ov.filter_query.clone(),
            total_window_count: ov.all_items.len(),
            ghost_app_ids,
            selected_ghost_app_id,
            scroll_x: ov.camera_x,
            scroll_y: ov.camera_y,
            stashed_window_count: self.core.stash_len(),
            stash_only: ov.stash_only,
        })
    }

    fn build_input_snapshot(&self) -> InputSnapshot {
        let (cursor_theme, cursor_size) = self.effective_cursor_config();
        InputSnapshot {
            keyboard: self.xkb_runtime.snapshot().clone(),
            cursor: CursorSnapshot {
                theme: cursor_theme,
                size: cursor_size,
            },
            devices: self.device_summaries.clone(),
        }
    }

    #[must_use]
    pub fn enriched_output_summaries(&self) -> Vec<kylver_protocol::ipc::OutputSummary> {
        let mut outputs = self.ordered_output_summaries();
        let now = std::time::Instant::now();
        for out in &mut outputs {
            if let Some(managed) = self.outputs.output_by_name(&out.name) {
                let serial = (!out.serial.trim().is_empty()).then_some(out.serial.as_str());
                let edid = crate::color_management::edid_calibration_from_summary(out);
                let cal = self
                    .hdr_store
                    .effective_calibration(&out.name, serial, edid);
                out.effective_peak_nits = cal.effective_peak_nits.round() as u32;
                out.hdr_revert_remaining_secs = self.hdr_revert_remaining_secs(managed.id, now);
                out.fps = Some(self.perf.output_fps(managed.id).unwrap_or(0));
                if out.enabled {
                    let resolved = self.resolved_output_wallpaper(managed.id);
                    out.wallpaper = resolved.path;
                    out.wallpaper_fit = Some(resolved.fit);
                    out.wallpaper_source = Some(resolved.source.as_str().to_owned());
                }
                out.exclusive_zones = None;
                out.usable_bounds_logical = None;
                if managed.is_independent()
                    && let Some(core_out) = self.core.output(managed.id)
                {
                    let insets = core_out.insets.clamped();
                    let usable = core_out.usable_global_rect();
                    out.exclusive_zones =
                        Some([insets.top, insets.right, insets.bottom, insets.left]);
                    out.usable_bounds_logical = Some([
                        usable.x.round() as i32,
                        usable.y.round() as i32,
                        usable.width.max(0.0).round() as i32,
                        usable.height.max(0.0).round() as i32,
                    ]);
                }
            }
        }
        outputs
    }

    pub(crate) fn active_keybind_summaries(&self) -> Vec<KeybindSummary> {
        self.workflow_registry
            .active_bindings(self.core.active_layout_id())
            .into_iter()
            .map(|kb| KeybindSummary {
                id: kb.id,
                chord: kb.chord,
                default_chord: kb.default_chord,
                label: kb.label,
                description: kb.description,
                category: kb.category,
                overridden: kb.overridden,
                layout: kb.layout,
            })
            .collect()
    }

    #[must_use]
    pub fn compositor_snapshot(&self) -> CompositorSnapshot {
        let theme = self.theme_store.snapshot();
        let roundness_percent = (theme.tokens.roundness * 100.0).round().clamp(0.0, 200.0) as u16;
        let perf_snap = self.perf.snapshot();
        let compositor_fps = self
            .perf
            .output_fps(self.core.focused_output())
            .unwrap_or(perf_snap.fps);
        let outputs = self.enriched_output_summaries();
        let windows = self.window_summaries();
        let blocked = self.capture_blocked();
        CompositorSnapshot {
            structural_revision: self.structural_revision,
            keyboard_owner: self.keyboard_owner(),
            pointer_target: self.pointer_target(),
            blocking_modal: self.blocking_modal(),
            settling: !blocked
                && (self.reconciler.is_animating() || windows.iter().any(|w| w.settling)),
            max_outcome_strength: self.max_outcome_strength,
            wayland_display: self.socket_name.clone(),
            xwayland_display: self.xwayland_display.clone(),
            available_layouts: self.core.enabled_layouts(),
            focused_window_id: self.core.focused_window().map(|id| id.0),
            shell_connected: self.shell.is_connected(),
            theme_name: theme.tokens.name.clone(),
            roundness_percent,
            workspace_count: self.core.workspace_count(),
            workspace_switching: self.core.workspace_switching(),
            wallpaper_mode: theme.wallpaper_config.mode,
            windows,
            outputs,
            panels: self.shell.panel_summaries(),
            layer_surfaces: self.layer_shell.summaries(|oid| {
                self.outputs
                    .get(oid)
                    .map(|out| out.info.name.clone())
                    .unwrap_or_default()
            }),
            capture: self.capture.status_snapshot(),
            overview: self.build_overview_snapshot(),
            night_light: Some(self.night_light_snapshot()),
            compositor_fps,
            compositor_cpu_tenths: perf_snap.cpu_tenths,
            shell_ownership_mode: Some(self.shell_ownership_mode.as_str().to_owned()),
            shell_disable_reason: self.shell_disable_reason.map(|r| r.as_str().to_owned()),
            shell_supervisor_state: Some(self.shell_supervisor_status.as_str().to_owned()),
            shell_restart_count: Some(self.shell_restart_count),
            xwayland_restart_count: Some(self.xwayland_restart_count),
            locked: self.core.is_locked(),
            dpms_on: self.core.is_dpms_on(),
            input: self.build_input_snapshot(),
            keyboard_locks: self.keyboard_locks,
            wayland_inhibitors: self.wayland_inhibitors(),
            gpus: self.gpu_summaries.clone(),
            gpu_config: self.monitor_store.gpu_config().clone(),
            app_hotkeys: self.hotkeys.summaries(),
        }
    }

    #[must_use]
    pub const fn is_session_locked(&self) -> bool {
        self.core.is_locked()
    }

    #[must_use]
    pub fn public_compositor_snapshot(&self) -> CompositorSnapshot {
        let mut snapshot = self.compositor_snapshot();
        snapshot.wayland_inhibitors.clear();
        if self.core.is_locked() {
            snapshot.windows.clear();
            snapshot.focused_window_id = None;
            snapshot.overview = None;
            snapshot.input.devices.clear();
            snapshot.app_hotkeys.clear();
            snapshot.locked = true;
        }
        snapshot
    }

    pub fn sync_gpu_summaries(&mut self, summaries: Vec<kylver_protocol::ipc::GpuSummary>) -> bool {
        if self.gpu_summaries != summaries {
            self.gpu_summaries = summaries;
            self.state_revision = self.state_revision.wrapping_add(1);
            return true;
        }
        false
    }

    pub fn set_output_gpu_telemetry(
        &mut self,
        output_id: kylver_core::OutputId,
        gpu_pci_slot: Option<String>,
        direct_scanout_hits: u64,
    ) -> bool {
        if let Some(managed) = self.outputs.get_mut(output_id) {
            let slot_changed = managed.info.gpu_pci_slot != gpu_pci_slot;
            if slot_changed {
                managed.info.gpu_pci_slot = gpu_pci_slot;
            }
            managed.info.direct_scanout_hits = direct_scanout_hits;
            return slot_changed;
        }
        false
    }

    pub fn sync_shell_supervisor_telemetry(
        &mut self,
        mode: ShellOwnershipMode,
        status: SupervisorStatus,
        restart_count: u32,
    ) {
        self.shell_ownership_mode = mode;
        self.shell_supervisor_status = status;
        self.shell_restart_count = restart_count;
    }

    pub fn request_shell_restart(&mut self) {
        self.pending_shell_restart = true;
        self.shell_restart_phase = super::ShellRestartPhase::Idle;
    }

    #[must_use]
    pub fn take_pending_shell_restart(&mut self) -> bool {
        std::mem::take(&mut self.pending_shell_restart)
    }

    pub fn record_shell_restart_spawned(&mut self, connect_seq_before: u64) {
        self.shell_restart_phase =
            super::ShellRestartPhase::WaitingForConnect { connect_seq_before };
    }

    pub fn record_shell_restart_failed(&mut self, message: String) {
        self.shell_restart_phase = super::ShellRestartPhase::Failed(message);
    }

    pub fn reset_shell_restart_phase(&mut self) {
        self.shell_restart_phase = super::ShellRestartPhase::Idle;
    }

    #[must_use]
    pub fn poll_shell_restart_outcome(&self) -> Option<Result<(), &str>> {
        if self.pending_shell_restart {
            return None;
        }
        match &self.shell_restart_phase {
            super::ShellRestartPhase::Idle => None,
            super::ShellRestartPhase::WaitingForConnect { connect_seq_before } => {
                (self.shell.manager_connect_seq() > *connect_seq_before).then_some(Ok(()))
            }
            super::ShellRestartPhase::Failed(message) => Some(Err(message.as_str())),
        }
    }

    pub fn record_presented_frame_for_output(&mut self, output_id: kylver_core::OutputId) {
        self.perf.record_frame_for_output(output_id);
    }

    fn window_output_info(
        &self,
        id: kylver_core::WindowId,
    ) -> (Option<kylver_core::OutputId>, String) {
        let output_id = self
            .core
            .output_for_window(id)
            .or_else(|| self.focused_output().map(|m| m.id));
        let output_name = output_id
            .and_then(|oid| self.outputs.get(oid))
            .map(|m| m.info.name.clone())
            .unwrap_or_default();
        (output_id, output_name)
    }

    fn summary_modal_parent(&self, id: kylver_core::WindowId) -> Option<u64> {
        if !self.modal_windows.contains(&id) {
            return None;
        }
        self.modal_parent_window(id).map(|parent| parent.0)
    }

    fn build_window_summary(
        &self,
        id: kylver_core::WindowId,
        focused: Option<kylver_core::WindowId>,
    ) -> Option<WindowSummary> {
        let win_state = self.core.window(id)?;
        let (app_id, title) = self
            .windows
            .get(&id)
            .map(managed_window_metadata)
            .unwrap_or_default();
        let (icon_name, icon_path) = self.toplevel_icon.window_icon_metadata(id);
        let (tag, description) = self.toplevel_tag.window_metadata(id);
        let pose = self
            .visual_pose(id)
            .unwrap_or_else(|| win_state.desired_pose.clone());
        let geometry = logical_bounds(&pose);
        let desired = logical_bounds(&win_state.desired_pose);
        let awaiting_pose = win_state.workspace_key() == self.core.focused_workspace_key()
            && self.reconciler.visual_pose_ref(id).is_none();
        let settling = self.reconciler.is_window_geometry_animating(id)
            || (!self.core.is_overview_active()
                && !win_state.is_hidden()
                && self.is_window_visible(id)
                && (awaiting_pose || geometry != desired));
        let (output_id, output_name) = self.window_output_info(id);
        let (content_is_hdr, content_transfer, content_primaries, content_max_nits) =
            self.window_content_color_telemetry(id);
        let (hdr_override_source, has_hdr_override) =
            self.window_hdr_override_summary(id, output_id);
        let (decoration_insets, content_bounds_logical) = self.window_content_geometry(id, &pose);

        Some(WindowSummary {
            id: id.0,
            app_id,
            title,
            workspace_id: win_state.workspace,
            focused: focused == Some(id),
            floating: win_state.floating,
            fullscreen: win_state.fullscreen,
            maximized: win_state.maximized,
            urgent: win_state.urgent,
            geometry,
            desired_bounds_logical: Some(desired),
            visual_bounds_logical: Some(geometry),
            decoration_insets: Some(decoration_insets),
            content_bounds_logical: Some(content_bounds_logical),
            settling,
            modal_parent: self.summary_modal_parent(id),
            stashed: win_state.stashed,
            minimized: win_state.minimized,
            suspend_state: win_state.stash_suspend_state.as_str().to_owned(),
            output_name,
            content_is_hdr,
            content_transfer,
            content_primaries,
            content_max_nits,
            hdr_override_source,
            has_hdr_override,
            icon_name,
            icon_path,
            tag,
            description,
        })
    }

    fn window_hdr_override_summary(
        &self,
        id: kylver_core::WindowId,
        output_id: Option<kylver_core::OutputId>,
    ) -> (String, bool) {
        match output_id.and_then(|oid| self.resolve_window_hdr_on_output(id, oid)) {
            Some(res) => (
                res.resolved.source.as_str().to_owned(),
                res.resolved.source != kylver_tokens::hdr::HdrRuleSource::OutputDefault,
            ),
            None => (
                kylver_tokens::hdr::HdrRuleSource::OutputDefault
                    .as_str()
                    .to_owned(),
                false,
            ),
        }
    }

    #[must_use]
    pub fn window_summaries(&self) -> Vec<WindowSummary> {
        let focused = self.core.focused_window();
        self.core
            .window_order()
            .iter()
            .copied()
            .chain(self.core.minimized_window_order().iter().copied())
            .chain(self.core.stashed_window_order())
            .filter_map(|id| self.build_window_summary(id, focused))
            .collect()
    }

    pub(crate) fn shell_compositor_snapshot(&self) -> CompositorSnapshot {
        let mut snapshot = self.compositor_snapshot();
        // Keep the shell state_snapshot event within MAX_INLINE_SHELL_REPLY_BYTES.
        for out in &mut snapshot.outputs {
            out.wallpaper_source = None;
            out.layout_runtime = self.layout_runtime_for(out);
        }
        snapshot
    }

    pub fn push_shell_state_snapshot(&mut self) {
        self.state_revision = self.state_revision.wrapping_add(1);
        if !self.shell.is_connected() {
            return;
        }
        let snapshot = self.shell_compositor_snapshot();
        self.sync_layout_runtime(&snapshot);
        if let Ok(json) = serde_json::to_string(&snapshot) {
            self.shell.broadcast_state_snapshot(json);
        }
        if self.shell.last_keybinds_layout() != Some(self.core.active_layout_id()) {
            self.push_shell_keybinds_snapshot();
        }
    }

    pub fn push_shell_keybinds_snapshot(&mut self) {
        if !self.shell.is_connected() {
            return;
        }
        let keybinds = self.active_keybind_summaries();
        if let Ok(json) = serde_json::to_string(&keybinds) {
            self.shell
                .broadcast_keybinds_snapshot(self.core.active_layout_id(), json);
        }
    }
}
