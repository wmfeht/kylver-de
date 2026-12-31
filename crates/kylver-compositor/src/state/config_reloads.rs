// SPDX-License-Identifier: MIT

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use kylver_core::Action;
use tracing::{info, warn};

use crate::{
    frame_scheduling::FrameSchedulingConfig,
    stash::{OverviewConfig, StashConfig, SystemBellConfig, TerminalConfig, WorkspaceConfig},
    theme_watch::ThemeWatcher,
};

use super::{
    KylverState, SETTINGS_APP_ID, SettingsLaunchOutcome, resolve_settings_binary,
    send_settings_focus_async, settings_socket_path,
};

impl KylverState {
    fn notify_existing_settings(
        &self,
        window_id: kylver_core::WindowId,
        normalized_page: Option<String>,
    ) -> SettingsLaunchOutcome {
        let socket_path = self
            .settings_socket_override
            .clone()
            .unwrap_or_else(settings_socket_path);
        send_settings_focus_async(socket_path, normalized_page);
        SettingsLaunchOutcome::Focused { window_id }
    }

    pub fn open_settings(&mut self, page: Option<String>) -> SettingsLaunchOutcome {
        let normalized_page = page.map(|p| p.trim().to_owned()).filter(|p| !p.is_empty());

        if let Some(window_id) = self.find_window_by_app_id(SETTINGS_APP_ID)
            && self.focus_window(window_id)
        {
            return self.notify_existing_settings(window_id, normalized_page);
        }

        if let Some(window_id) = self.find_stashed_window_by_app_id(SETTINGS_APP_ID) {
            let target_workspace = self.core.active_workspace();
            self.dispatch(Action::UnstashWindow {
                id: window_id,
                target_workspace,
            });
            if self.core.window(window_id).is_some_and(|w| !w.stashed) {
                if self.core.focused_window() != Some(window_id) && !self.core.overview().active {
                    let _ = self.focus_window(window_id);
                }
                return self.notify_existing_settings(window_id, normalized_page);
            }
            let reason = format!(
                "Failed to restore stashed Kylver Settings window {}; run `kylverctl window unstash {}` or close it and try again",
                window_id.0, window_id.0
            );
            warn!(window_id = window_id.0, "{reason}");
            return SettingsLaunchOutcome::Failed { reason };
        }

        #[cfg(test)]
        let program = self
            .settings_bin_override
            .clone()
            .unwrap_or_else(resolve_settings_binary);
        #[cfg(not(test))]
        let program = resolve_settings_binary();
        let args: Vec<String> = normalized_page.into_iter().collect();
        self.dispatch(Action::Spawn {
            program: program.clone(),
            args: args.clone(),
        });
        SettingsLaunchOutcome::Spawned { program, args }
    }

    pub fn set_stash_config(&mut self, config: StashConfig) {
        self.stash.set_config(config);
        self.reevaluate_stashed_windows();
    }

    pub fn set_overview_config(&mut self, config: OverviewConfig) {
        let sanitized = config.sanitized();
        let show_top_chrome_changed =
            self.core.overview_show_top_chrome() != sanitized.show_top_chrome;
        self.core
            .set_overview_config(sanitized.cell_size, sanitized.max_ghost_cards);
        self.core
            .set_overview_show_top_chrome(sanitized.show_top_chrome);
        self.metadata_revision = self.metadata_revision.wrapping_add(1);
        if show_top_chrome_changed {
            self.needs_redraw = true;
            self.push_shell_state_snapshot();
        }
    }

    #[must_use]
    pub const fn workspace_count(&self) -> u32 {
        self.core.workspace_count()
    }

    pub fn set_workspace_count(&mut self, count: u32) {
        if self.core.set_workspace_count(count) {
            self.metadata_revision = self.metadata_revision.wrapping_add(1);
            self.needs_redraw = true;
            self.push_shell_state_snapshot();
        }
    }

    pub fn set_workspace_switching(&mut self, mode: kylver_core::WorkspaceSwitchingMode) {
        if self.core.workspace_switching() != mode {
            self.dispatch(Action::SetWorkspaceSwitching(mode));
            self.metadata_revision = self.metadata_revision.wrapping_add(1);
            self.needs_redraw = true;
            self.push_shell_state_snapshot();
        }
    }

    #[must_use]
    pub const fn frame_scheduling_config(&self) -> FrameSchedulingConfig {
        self.frame_scheduling
    }

    pub fn set_frame_scheduling_config(&mut self, config: FrameSchedulingConfig) {
        self.frame_scheduling = config.sanitized();
    }

    pub fn reload_shell_toml_config(&mut self) {
        self.reload_shell_toml_from_paths(&FrameSchedulingConfig::default_config_paths());
    }

    pub fn reload_shell_toml_from_paths(&mut self, paths: &[PathBuf]) {
        let ws_cfg = WorkspaceConfig::load_layered(paths);
        self.set_stash_config(StashConfig::load_layered(paths));
        self.set_overview_config(OverviewConfig::load_layered(paths));
        self.set_workspace_count(ws_cfg.workspace_count);
        self.set_workspace_switching(ws_cfg.workspace_switching);
        self.set_frame_scheduling_config(FrameSchedulingConfig::load_layered(paths));
        self.set_system_bell_mode(SystemBellConfig::load_layered(paths).system_bell_mode);
        self.perf_telemetry_enabled =
            crate::stash::PerfTelemetryConfig::load_layered(paths).enabled;
        self.terminal_cmd = TerminalConfig::load_layered(paths).resolve_spec();
        self.locker_command_config =
            kylver_tokens::LockProcessConfig::load_layered(paths).to_locker_command_config();
        self.reload_shell_ownership_from_paths(paths);
    }

    fn reload_shell_ownership_from_paths(&mut self, paths: &[PathBuf]) {
        if matches!(
            self.shell_disable_reason,
            Some(
                kylver_tokens::ShellDisableReason::CliFlag
                    | kylver_tokens::ShellDisableReason::EnvVar
            )
        ) {
            return;
        }
        let shell_cfg = kylver_tokens::ShellProcessConfig::load_layered(paths);
        let desired_mode = if shell_cfg.enabled {
            self.base_shell_ownership
        } else {
            crate::ShellOwnershipMode::Disabled
        };
        let next_reason = (!shell_cfg.enabled).then_some(kylver_tokens::ShellDisableReason::Config);
        if self.shell_disable_reason != next_reason {
            self.shell_disable_reason = next_reason;
            self.push_shell_state_snapshot();
        }
        if desired_mode != self.shell_ownership_mode {
            self.pending_shell_ownership_mode = Some(desired_mode);
        } else {
            self.pending_shell_ownership_mode = None;
        }
    }

    pub fn reload_layouts(&mut self) {
        if let Some(watcher) = &mut self.plugin_watcher {
            watcher.refresh_watches();
        }
        self.sync_reloaded_layouts();
        info!(
            active_layout = %self.layout_registry.active_id(),
            layouts = ?self.core.available_layouts(),
            "reloaded Luau layout plugins"
        );
    }

    fn sync_reloaded_layouts(&mut self) {
        self.layout_registry.rescan_and_reload();
        let available_layouts = self.layout_registry.ordered_layout_ids();
        let default_layout = self.layout_registry.active_id().to_owned();
        self.dispatch(Action::SetAvailableLayouts {
            layouts: available_layouts,
            default_layout,
        });
        self.reload_workspace_layouts();
        self.dispatch(Action::Relayout);
        self.metadata_revision = self.metadata_revision.wrapping_add(1);
        self.needs_redraw = true;
        self.push_shell_state_snapshot();
    }

    fn poll_luau_plugin_watcher(&mut self) {
        let changed = self.plugin_watcher.as_mut().is_some_and(|watcher| {
            let attached = watcher.refresh_watches();
            watcher.poll_changed() || attached
        });
        if !changed {
            return;
        }
        info!(
            active_layout = %self.layout_registry.active_id(),
            active_decoration = %self.decoration_registry.active_id(),
            "detected Luau plugin change; reloading layouts, decorations, and workflows"
        );
        self.workflow_registry.rescan_and_reload();
        self.reconcile_hotkeys_with_compositor_binds();
        self.decoration_registry.rescan_and_reload();
        self.push_shell_keybinds_snapshot();
        self.decorations_dirty = true;
        self.sync_reloaded_layouts();
    }

    fn poll_theme_watcher(&mut self) {
        let theme_changed = self
            .theme_watcher
            .as_ref()
            .is_some_and(ThemeWatcher::poll_changed);
        if !theme_changed {
            return;
        }
        let prev = self.theme_store.snapshot();
        let next = self.theme_store.reload();
        if (&prev.tokens, &prev.active_preset, &prev.wallpaper_config)
            == (&next.tokens, &next.active_preset, &next.wallpaper_config)
        {
            return;
        }
        info!(
            theme = %next.tokens.name,
            active_preset = %next.active_preset,
            decoration = %next.tokens.decoration,
            "detected theme.toml change; reloaded compositor theme"
        );
        self.apply_reloaded_theme_snapshot(&next);
    }

    fn poll_input_watcher(&mut self) {
        let input_changed = self
            .input_watcher
            .as_ref()
            .is_some_and(ThemeWatcher::poll_changed);
        if !input_changed {
            return;
        }
        match self.input_store.reload() {
            Ok(true) => {
                info!("detected input.toml change; applying updated input configuration");
                self.apply_input_config();
                self.reconcile_hotkeys_with_compositor_binds();
            }
            Ok(false) => {}
            Err(err) => {
                warn!(
                    error = %err,
                    "detected input.toml change but reload failed; preserving previous config"
                );
            }
        }
    }

    fn poll_hdr_watcher(&mut self) {
        let changed = self
            .hdr_watcher
            .as_ref()
            .is_some_and(ThemeWatcher::poll_changed);
        if changed {
            let prev_force = self.capture_force_hdr_capable_flags();
            match self.hdr_store.reload_if_external_change() {
                crate::hdr_store::HdrReloadOutcome::Reloaded => {
                    info!("detected external hdr.toml change; reloaded HDR configuration");
                    self.recompute_all_output_hdr_capabilities(Some(&prev_force));
                    let outputs: Vec<_> = self
                        .outputs
                        .iter()
                        .map(|m| (m.id, m.info.clone()))
                        .collect();
                    for (oid, info) in outputs {
                        let _ = self.reload_output_calibration_with_primaries(oid, &info);
                    }
                    self.notify_all_hdr_state_changed();
                }
                crate::hdr_store::HdrReloadOutcome::IgnoredSelfWrite
                | crate::hdr_store::HdrReloadOutcome::Unchanged
                | crate::hdr_store::HdrReloadOutcome::ReloadFailed => {}
            }
        }
        let now = Instant::now();
        let _ = self.hdr_store.poll_debounced_write(now);
        if !self
            .hdr_store
            .prune_expired_calibration_patches(now)
            .is_empty()
        {
            self.needs_redraw = true;
        }
        let _ = self.tick_display_confirmations(now);
    }

    pub fn poll_plugin_reloads(&mut self) {
        let now = Instant::now();
        if now.saturating_duration_since(self.last_plugin_poll) < Duration::from_millis(250) {
            return;
        }
        self.last_plugin_poll = now;

        self.poll_luau_plugin_watcher();

        if self
            .keybinds_watcher
            .as_ref()
            .is_some_and(ThemeWatcher::poll_changed)
        {
            info!("detected keybinds.toml change; reloading workflows");
            self.workflow_registry.rescan_and_reload();
            self.reconcile_hotkeys_with_compositor_binds();
            self.decorations_dirty = true;
            self.needs_redraw = true;
            self.push_shell_keybinds_snapshot();
        }

        if self
            .layouts_config_watcher
            .as_ref()
            .is_some_and(ThemeWatcher::poll_changed)
        {
            info!("detected layouts.toml change; reloading persisted workspace layouts");
            self.reload_workspace_layouts();
        }

        self.poll_theme_watcher();
        self.poll_input_watcher();
        self.poll_hdr_watcher();
        self.poll_rules_watcher();
        let _ = self.session_management.flush_due(now);
        if self.refresh_sync_opacity_plugins_if_changed() {
            self.needs_redraw = true;
        }

        if self
            .shell_config_watcher
            .as_ref()
            .is_some_and(ThemeWatcher::poll_changed)
        {
            info!(
                "detected shell.toml/kylver.toml change; reloading [general], [stash], [overview], and [compositor] config"
            );
            self.reload_shell_toml_config();
        }

        if self.perf_telemetry_enabled && self.perf.poll() {
            self.push_shell_state_snapshot();
        }
    }

    pub fn poll_config_reloads(&mut self) {
        self.poll_plugin_reloads();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ShellOwnershipMode;
    use kylver_core::Size;
    use kylver_tokens::{LockerCommandConfig, ShellDisableReason};
    use smithay::reexports::wayland_server::Display;

    fn test_state() -> KylverState {
        let display: Display<KylverState> = Display::new().expect("display");
        KylverState::new(
            display.handle(),
            "kylver-config-reload-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("state")
    }

    #[test]
    fn reload_updates_overview_chrome_lock_command_and_shell_ownership() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let shell_toml = tmp.path().join("shell.toml");
        let kylver_toml = tmp.path().join("kylver.toml");
        let paths = [shell_toml.clone(), kylver_toml.clone()];

        let mut state = test_state();
        state.base_shell_ownership = ShellOwnershipMode::ExternalSystemd;
        state.shell_ownership_mode = ShellOwnershipMode::ExternalSystemd;

        std::fs::write(
            &shell_toml,
            "[overview]\nshow_top_chrome = false\n[lock]\nbuiltin_locker = false\n[shell]\nenabled = false\n",
        )
        .expect("write shell.toml");
        state.reload_shell_toml_from_paths(&paths);
        assert!(!state.core.overview_show_top_chrome());
        assert_eq!(state.locker_command_config, LockerCommandConfig::Disabled);
        assert_eq!(state.shell_disable_reason, Some(ShellDisableReason::Config));
        assert_eq!(
            state.take_pending_shell_ownership_mode(),
            Some(ShellOwnershipMode::Disabled)
        );

        state.shell_ownership_mode = ShellOwnershipMode::Disabled;
        std::fs::write(
            &kylver_toml,
            "[overview]\nshow_top_chrome = true\n[lock]\ncommand = [\"hyprlock\", \"--immediate\"]\n[shell]\nenabled = true\n",
        )
        .expect("write kylver.toml");
        state.reload_shell_toml_from_paths(&paths);
        assert!(state.core.overview_show_top_chrome());
        assert_eq!(
            state.locker_command_config,
            LockerCommandConfig::CustomCommand {
                program: "hyprlock".to_owned(),
                args: vec!["--immediate".to_owned()],
            }
        );
        assert_eq!(state.shell_disable_reason, None);
        assert_eq!(
            state.take_pending_shell_ownership_mode(),
            Some(ShellOwnershipMode::ExternalSystemd)
        );

        for reason in [ShellDisableReason::CliFlag, ShellDisableReason::EnvVar] {
            state.shell_ownership_mode = ShellOwnershipMode::Disabled;
            state.shell_disable_reason = Some(reason);
            state.reload_shell_toml_from_paths(&paths);
            assert_eq!(state.shell_disable_reason, Some(reason));
            assert_eq!(state.take_pending_shell_ownership_mode(), None);
        }
    }
}
