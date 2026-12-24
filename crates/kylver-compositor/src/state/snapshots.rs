// SPDX-License-Identifier: MIT

//! Compositor state snapshots, window summaries, and shell supervisor telemetry on
//! [`KylverState`].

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

    /// Returns [`kylver_protocol::ipc::OutputSummary`] entries enriched with live calibrated
    /// `effective_peak_nits` and active `hdr_revert_remaining_secs` countdowns.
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
                if out.enabled {
                    let resolved = self.resolved_output_wallpaper(managed.id);
                    out.wallpaper = resolved.path;
                    out.wallpaper_fit = Some(resolved.fit);
                }
                if let Some(core_out) = self.core.output(managed.id) {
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

    /// Builds a structured [`CompositorSnapshot`] reflecting live workspaces, layouts, open
    /// windows, outputs, theme metadata, and mounted `kylver-shell` panels.
    #[must_use]
    pub fn compositor_snapshot(&self) -> CompositorSnapshot {
        let theme = self.theme_store.snapshot();
        let roundness_percent = (theme.tokens.roundness * 100.0).round().clamp(0.0, 200.0) as u16;
        let perf_snap = self.perf.snapshot();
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
            available_layouts: self.core.available_layouts().to_vec(),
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
            capture: self.capture.status_snapshot(),
            overview: self.build_overview_snapshot(),
            night_light: Some(self.night_light_snapshot()),
            compositor_fps: perf_snap.fps,
            compositor_cpu_tenths: perf_snap.cpu_tenths,
            shell_ownership_mode: Some(self.shell_ownership_mode.as_str().to_owned()),
            shell_supervisor_state: Some(self.shell_supervisor_status.as_str().to_owned()),
            shell_restart_count: Some(self.shell_restart_count),
            xwayland_restart_count: Some(self.xwayland_restart_count),
            locked: self.core.is_locked(),
            dpms_on: self.core.is_dpms_on(),
            input: self.build_input_snapshot(),
            keyboard_locks: self.keyboard_locks,
            wayland_inhibitors: self.wayland_inhibitors(),
        }
    }

    /// Returns `true` while the compositor session is in any locked phase (`Locking`, `Locked`, or
    /// `LockedCrashed`).
    #[must_use]
    pub const fn is_session_locked(&self) -> bool {
        self.core.is_locked()
    }

    /// Builds a security-redacted [`CompositorSnapshot`] suitable for external control IPC and
    /// session D-Bus consumers.
    ///
    /// While the session is locked (`Locking`, `Locked`, or `LockedCrashed`), open window titles,
    /// app IDs, focused window ID, overview state, and connected input devices are redacted so
    /// background processes cannot enumerate desktop contents or attached hardware (keyboard layout
    /// state remains available for lock-screen indicators).
    #[must_use]
    pub fn public_compositor_snapshot(&self) -> CompositorSnapshot {
        let mut snapshot = self.compositor_snapshot();
        snapshot.wayland_inhibitors.clear();
        if self.core.is_locked() {
            snapshot.windows.clear();
            snapshot.focused_window_id = None;
            snapshot.overview = None;
            snapshot.input.devices.clear();
            snapshot.locked = true;
        }
        snapshot
    }

    /// Synchronizes live [`crate::shell_supervisor::ShellSupervisor`] ownership mode, status, and
    /// restart count into [`KylverState`] telemetry fields exposed by [`Self::compositor_snapshot`].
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

    /// Consumes and returns any queued `ControlRequest::ShellRestart` request.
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

    /// Records a presented compositor frame for live FPS telemetry.
    pub fn record_presented_frame(&mut self) {
        self.perf.record_frame();
    }

    fn window_content_geometry(
        &self,
        id: kylver_core::WindowId,
        pose_rect: kylver_core::Rect,
    ) -> ([i32; 4], [i32; 4]) {
        let insets = crate::ssd_input::window_content_insets(
            self,
            id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let content = insets.content_rect(pose_rect);
        (
            [
                insets.top.max(0.0).round() as i32,
                insets.right.max(0.0).round() as i32,
                insets.bottom.max(0.0).round() as i32,
                insets.left.max(0.0).round() as i32,
            ],
            [
                content.x.round() as i32,
                content.y.round() as i32,
                content.width.max(0.0).round() as i32,
                content.height.max(0.0).round() as i32,
            ],
        )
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
        let pose = self
            .visual_pose(id)
            .unwrap_or_else(|| win_state.desired_pose.clone());
        let geometry = logical_bounds(&pose);
        let desired = logical_bounds(&win_state.desired_pose);
        let awaiting_pose = win_state.workspace_key() == self.core.focused_workspace_key()
            && self.reconciler.visual_pose_ref(id).is_none();
        let settling = self.reconciler.is_window_geometry_animating(id)
            || (!self.core.is_overview_active()
                && !win_state.stashed
                && self.is_window_visible(id)
                && (awaiting_pose || geometry != desired));
        let (output_id, output_name) = self.window_output_info(id);
        let (content_is_hdr, content_transfer, content_primaries, content_max_nits) =
            self.window_content_color_telemetry(id);
        let (hdr_override_source, has_hdr_override) =
            self.window_hdr_override_summary(id, output_id);
        let (decoration_insets, content_bounds_logical) =
            self.window_content_geometry(id, pose.rect);
        let modal_parent = self
            .modal_windows
            .contains(&id)
            .then(|| self.modal_parent_window(id))
            .flatten()
            .map(|parent| parent.0);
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
            modal_parent,
            stashed: win_state.stashed,
            suspend_state: win_state.stash_suspend_state.as_str().to_owned(),
            output_name,
            content_is_hdr,
            content_transfer,
            content_primaries,
            content_max_nits,
            hdr_override_source,
            has_hdr_override,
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

    /// Returns structured summaries of all managed top-level windows across all workspaces.
    #[must_use]
    pub fn window_summaries(&self) -> Vec<WindowSummary> {
        let focused = self.core.focused_window();
        self.core
            .window_order()
            .iter()
            .copied()
            .chain(self.core.stashed_window_order())
            .filter_map(|id| self.build_window_summary(id, focused))
            .collect()
    }

    /// Pushes an updated JSON [`CompositorSnapshot`] over `kylver_shell_v1` if any trusted shell
    /// client is connected and the snapshot changed.
    pub fn push_shell_state_snapshot(&mut self) {
        self.state_revision = self.state_revision.wrapping_add(1);
        if !self.shell.is_connected() {
            return;
        }
        let snapshot = self.compositor_snapshot();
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
