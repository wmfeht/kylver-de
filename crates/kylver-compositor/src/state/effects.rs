// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_core::{
    Action, AudioAction, BrightnessAction, BrightnessTarget, Effect, MediaAction,
    NotificationAction, OutputId, Size, StashSuspendState, WindowId,
};
use kylver_protocol::ipc::{CaptureAction, CaptureAudioMode, CaptureOverlayMode, CaptureTarget};
use kylver_ssd::SsdInsets;
use smithay::{
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel,
    utils::{SERIAL_COUNTER, Serial},
    wayland::{
        shell::xdg::{ToplevelState, ToplevelStateSet},
        xdg_activation::XdgActivationToken,
    },
};
use tracing::{debug, info, warn};

use crate::{focus::FocusTarget, xwayland::ManagedWindow};

use super::{ContentResizeAnchor, KylverState, PendingResizeAnchor};

struct WindowConfigureSpec {
    id: WindowId,
    size: Size,
    activated: bool,
    tiled: bool,
    fullscreen: bool,
    maximized: bool,
    suspended: bool,
}

fn xdg_content_size(
    size: Size,
    insets: SsdInsets,
) -> smithay::utils::Size<i32, smithay::utils::Logical> {
    let width = (size.width as f32 - insets.left - insets.right).round() as i32;
    let height = (size.height as f32 - insets.top - insets.bottom).round() as i32;
    (width.max(1), height.max(1)).into()
}

pub(super) fn set_xdg_state_flag(
    states: &mut ToplevelStateSet,
    flag: xdg_toplevel::State,
    enabled: bool,
) {
    if enabled {
        states.set(flag);
    } else {
        states.unset(flag);
    }
}

pub(super) fn set_xdg_modes(
    states: &mut ToplevelStateSet,
    tiled: bool,
    maximized: bool,
    fullscreen: bool,
) {
    set_xdg_state_flag(states, xdg_toplevel::State::Fullscreen, fullscreen);
    set_xdg_state_flag(
        states,
        xdg_toplevel::State::Maximized,
        maximized && !fullscreen,
    );
    for edge in [
        xdg_toplevel::State::TiledLeft,
        xdg_toplevel::State::TiledRight,
        xdg_toplevel::State::TiledTop,
        xdg_toplevel::State::TiledBottom,
    ] {
        set_xdg_state_flag(states, edge, tiled && !fullscreen);
    }
}

fn build_shell_modal_payload(modal_id: &str, args_json: Option<String>) -> String {
    match args_json {
        Some(raw) if !raw.trim().is_empty() => {
            let parsed = serde_json::from_str::<serde_json::Value>(&raw)
                .unwrap_or(serde_json::Value::String(raw));
            serde_json::json!([modal_id, parsed]).to_string()
        }
        _ => serde_json::json!([modal_id]).to_string(),
    }
}

pub(crate) fn scrub_user_app_env(cmd: &mut std::process::Command) {
    cmd.env_remove("WAYLAND_SOCKET")
        .env_remove("MALLOC_ARENA_MAX")
        .env_remove("MALLOC_MMAP_THRESHOLD_")
        .env_remove("__GL_4718a5");
}

fn is_missing_terminal_spawn(action: &Action, terminal_cmd: &str) -> bool {
    terminal_cmd.trim().is_empty()
        && matches!(action, Action::Spawn { program, args } if args.is_empty() && program.trim().is_empty())
}

fn rewrite_terminal_spawn(action: &mut Action, terminal_cmd: &str) {
    let Action::Spawn { program, args } = action else {
        return;
    };
    if !args.is_empty() || program != terminal_cmd {
        return;
    }
    if let Some(term) = kylver_core::configured_terminal(program) {
        *program = term.program;
        *args = term.launch_args;
    }
}

impl KylverState {
    pub(super) fn resolve_configured_terminal(&self) -> Option<kylver_core::ResolvedTerminal> {
        kylver_core::configured_terminal(&self.terminal_cmd)
    }

    pub(super) fn normalize_terminal_spawn(&mut self, action: &mut Action) {
        if self.core.is_locked() {
            return;
        }
        if is_missing_terminal_spawn(action, &self.terminal_cmd) {
            self.notify_missing_terminal();
            return;
        }
        rewrite_terminal_spawn(action, &self.terminal_cmd);
    }

    pub(super) fn notify_missing_terminal(&mut self) {
        let body = kylver_core::missing_terminal_message();
        self.notify_terminal_error("No terminal emulator found", &body);
    }

    fn notify_terminal_error(&mut self, summary: &str, body: &str) {
        warn!(%summary, %body, "terminal launch failed");
        if self.shell.is_connected() {
            let args_json = serde_json::json!([summary, body]).to_string();
            self.shell
                .send_hardware_command("notifications", "notify", &args_json);
        }
    }

    pub(super) fn spawn_process_effect(&mut self, program: &str, args: &[String]) {
        let _ = self.spawn_process_effect_result(program, args);
    }

    pub(super) fn spawn_process_effect_result(
        &mut self,
        program: &str,
        args: &[String],
    ) -> Result<(), String> {
        #[cfg(test)]
        self.spawned_commands
            .push((program.to_owned(), args.to_vec()));
        info!(
            cmd = %program,
            ?args,
            wayland_display = %self.socket_name,
            xwayland_display = ?self.xwayland_display,
            "executing SpawnProcess effect"
        );
        let activation_token = self.mint_external_activation_token(None);
        let (xcursor_theme, cursor_size_px) = self.effective_cursor_config();
        let mut cmd = crate::rlimit::command(program);
        cmd.args(args)
            .env("WAYLAND_DISPLAY", &self.socket_name)
            .env("XDG_SESSION_TYPE", "wayland")
            .env("XDG_ACTIVATION_TOKEN", &activation_token)
            .env("XCURSOR_SIZE", cursor_size_px.to_string())
            .env("XCURSOR_THEME", xcursor_theme)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        scrub_user_app_env(&mut cmd);
        if std::env::var("RUST_LOG")
            .ok()
            .is_some_and(|v| v.starts_with("kylver="))
        {
            cmd.env_remove("RUST_LOG");
        }
        if let Some(ref xdisp) = self.xwayland_display {
            cmd.env("DISPLAY", xdisp);
        } else {
            cmd.env_remove("DISPLAY");
        }
        if let Err(err) = cmd.spawn() {
            self.xdg_activation_state
                .remove_token(&XdgActivationToken::from(activation_token));
            warn!(cmd = %program, error = %err, "failed to spawn process");
            if err.kind() == std::io::ErrorKind::NotFound
                && self
                    .resolve_configured_terminal()
                    .is_some_and(|term| term.program == program)
            {
                let body = format!(
                    "Configured terminal '{program}' was not found. {}",
                    kylver_core::missing_terminal_message()
                );
                self.notify_terminal_error("Terminal launch failed", &body);
            }
            return Err(format!("failed to spawn `{program}`: {err}"));
        }
        Ok(())
    }

    pub(super) fn execute_effects(&mut self, effects: Vec<Effect>) {
        let effects: Vec<Effect> = if self.suppress_focus_effects {
            effects
                .into_iter()
                .filter_map(super::dispatch::suppress_intermediate_focus_effect)
                .collect()
        } else {
            effects
        };
        let configured_ids: Vec<WindowId> = effects
            .iter()
            .filter_map(|fx| match fx {
                Effect::ConfigureWindow { id, .. } => Some(*id),
                _ => None,
            })
            .collect();
        for effect in effects {
            let defer_resume_configure = matches!(
                &effect,
                Effect::ResumeStashedWindow { id } if configured_ids.contains(id)
            );
            self.execute_effect(effect, defer_resume_configure);
        }
    }

    fn track_resize_grab_anchor(&mut self, id: WindowId, serial: Serial, next_size: Size) {
        let Some(kylver_core::ActiveGrab::Resize { window, edges, .. }) = self.core.active_grab()
        else {
            return;
        };
        if *window != id {
            return;
        }
        let anchor = ContentResizeAnchor::from_edges(*edges);
        if anchor.is_anchored() {
            self.pending_resize_anchors.insert(
                id,
                PendingResizeAnchor {
                    anchor,
                    serial: Some(serial),
                    target_content_size: next_size,
                },
            );
        } else {
            self.pending_resize_anchors.remove(&id);
        }
    }

    fn send_xdg_configure(
        &mut self,
        id: WindowId,
        force: bool,
        update: impl FnOnce(&mut ToplevelState),
    ) {
        if self.suppress_initial_configure_for == Some(id) {
            return;
        }
        let Some(ManagedWindow::Wayland(toplevel)) = self.windows.get(&id) else {
            return;
        };
        let (changed, size) = toplevel.with_pending_state(|pending| {
            let previous = pending.size;
            update(pending);
            (previous != pending.size, pending.size)
        });
        let serial = if force {
            toplevel.send_configure()
        } else if let Some(serial) = toplevel.send_pending_configure() {
            serial
        } else {
            return;
        };
        if changed && self.suppress_compositor_resize_serial_for != Some(id) {
            self.pending_compositor_resize_serial.insert(id, serial);
        }
        if let Some(size) = size {
            self.track_resize_grab_anchor(id, serial, Size::new(size.w, size.h));
        }
    }

    pub(crate) fn configure_xdg_placement(&mut self, id: WindowId, force: bool) {
        let Some(win) = self.core.prepare_placement_configure(id) else {
            return;
        };
        let size = win.configured_size;
        let tiled = win.configured_tiled;
        let maximized = win.configured_maximized;
        let fullscreen = win.configured_fullscreen;
        let insets = crate::ssd_input::configured_window_content_insets(self, id);
        self.send_xdg_configure(id, force, |pending| {
            if size.width > 0 && size.height > 0 {
                pending.size = Some(xdg_content_size(size, insets));
            }
            set_xdg_modes(&mut pending.states, tiled, maximized, fullscreen);
        });
    }

    pub(super) fn sync_window_configure_from_core(&mut self, id: WindowId) {
        let Some(win) = self.core.window(id) else {
            return;
        };
        let size = if win.configured_size.width > 0 && win.configured_size.height > 0 {
            win.configured_size
        } else {
            Size::new(
                (win.desired_pose.rect.width.round() as i32).max(1),
                (win.desired_pose.rect.height.round() as i32).max(1),
            )
        };
        let spec = WindowConfigureSpec {
            id,
            size,
            activated: win.activated,
            tiled: win.configured_tiled,
            fullscreen: win.configured_fullscreen,
            maximized: win.configured_maximized,
            suspended: win.configured_suspended,
        };
        self.execute_configure_window(&spec);
    }

    fn execute_configure_window(&mut self, spec: &WindowConfigureSpec) {
        if let Some(ManagedWindow::X11(x11)) = self.windows.get(&spec.id) {
            Self::sync_x11_modes(x11, spec.fullscreen, spec.maximized);
            let _ = x11.set_activated(spec.activated);
            return;
        }
        let suspended = spec.suspended || self.stash.is_window_frozen(spec.id);
        let insets = crate::ssd_input::configured_window_content_insets(self, spec.id);
        self.send_xdg_configure(spec.id, true, |pending| {
            pending.size = Some(xdg_content_size(spec.size, insets));
            let states = &mut pending.states;
            set_xdg_state_flag(states, xdg_toplevel::State::Activated, spec.activated);
            set_xdg_state_flag(states, xdg_toplevel::State::Suspended, suspended);
            set_xdg_modes(states, spec.tiled, spec.maximized, spec.fullscreen);
        });
    }

    fn execute_resume_stashed_window(&mut self, id: WindowId, defer_resume_configure: bool) {
        if let crate::stash::ThawOutcome::Failed { error, .. } = self.stash.resume_window(id) {
            self.record_stash_resume_failure(id, &error, Some(false));
            self.mirror_window_suspend_state(id, StashSuspendState::ProcessFrozen);
            self.push_shell_state_snapshot();
            return;
        }
        let _ = self.clear_stash_resume_failure(id);
        if let Some(ManagedWindow::Wayland(toplevel)) = self.windows.get(&id) {
            let was_suspended = toplevel.with_pending_state(|pending| {
                let had = pending.states.contains(xdg_toplevel::State::Suspended);
                pending.states.unset(xdg_toplevel::State::Suspended);
                had
            });
            if was_suspended && !defer_resume_configure {
                toplevel.send_configure();
            }
        }
        self.mirror_window_suspend_state(id, StashSuspendState::Active);
    }
}

struct GhostLaunchRequest<'a> {
    request_id: u64,
    desktop_id: &'a str,
    target_workspace: u32,
    target_output: OutputId,
}

impl KylverState {
    fn finish_overview_launch(&mut self, request_id: u64, error: Option<String>) {
        let ok = error.is_none();
        self.dispatch(Action::OverviewLaunchFinished {
            request_id,
            ok,
            error,
        });
    }

    fn spawn_ghost_fallback(
        &mut self,
        req: &GhostLaunchRequest<'_>,
        meta: &super::CachedGhostAppMeta,
        argv: (&str, &[String]),
    ) -> Result<(), String> {
        let (program, args) = argv;
        if meta.terminal {
            // Validate before wrapping in the terminal emulator so missing targets fail instead of spawning the terminal.
            kylver_protocol::exec::validate_executable(program)?;
            let Some(term) = self.resolve_configured_terminal() else {
                self.notify_missing_terminal();
                return Err("No terminal emulator found".to_owned());
            };
            let wrapped_args = term.wrap_exec_args(&meta.exec_argv);
            info!(
                desktop_id = %req.desktop_id,
                target_workspace = req.target_workspace,
                target_output = ?req.target_output,
                terminal = %term.program,
                program = %program,
                "kylver-shell disconnected; launching Terminal=true ghost app via configured terminal fallback"
            );
            return self.spawn_process_effect_result(&term.program, &wrapped_args);
        }
        info!(
            desktop_id = %req.desktop_id,
            target_workspace = req.target_workspace,
            target_output = ?req.target_output,
            program = %program,
            "kylver-shell disconnected; launching ghost app via cached exec_argv fallback"
        );
        self.spawn_process_effect_result(program, args)
    }

    fn execute_launch_desktop_app_fallback(&mut self, req: &GhostLaunchRequest<'_>) {
        let missing_msg = || {
            format!(
                "Shell disconnected and no launch command cached for `{}`",
                req.desktop_id
            )
        };
        let Some(meta) = self.app_catalog_cache.get(req.desktop_id).cloned() else {
            warn!(
                desktop_id = %req.desktop_id,
                target_workspace = req.target_workspace,
                target_output = ?req.target_output,
                "cannot launch overview ghost app: kylver-shell disconnected and no fallback exec_argv cached"
            );
            self.finish_overview_launch(req.request_id, Some(missing_msg()));
            return;
        };
        let Some((program, args)) = meta
            .exec_argv
            .split_first()
            .filter(|(p, _)| !p.trim().is_empty())
        else {
            warn!(
                desktop_id = %req.desktop_id,
                target_workspace = req.target_workspace,
                target_output = ?req.target_output,
                "cannot launch overview ghost app: kylver-shell disconnected and no fallback exec_argv cached"
            );
            self.finish_overview_launch(req.request_id, Some(missing_msg()));
            return;
        };
        let spawn_result = self.spawn_ghost_fallback(req, &meta, (program, args));
        if spawn_result.is_ok() {
            // Record affinity only after spawn succeeds so failures never poison future windows.
            self.record_ghost_launch_affinity(
                (req.request_id, req.desktop_id),
                (req.target_workspace, req.target_output),
                Instant::now(),
            );
        }
        self.finish_overview_launch(req.request_id, spawn_result.err());
    }

    fn execute_launch_desktop_app(&mut self, req: GhostLaunchRequest<'_>) {
        match self.shell.send_launch_desktop_app_tracked(
            req.request_id,
            req.desktop_id,
            req.target_workspace,
        ) {
            crate::shell_protocol::LaunchDesktopAppDispatch::Tracked(client_id) => {
                self.record_ghost_launch_affinity(
                    (req.request_id, req.desktop_id),
                    (req.target_workspace, req.target_output),
                    Instant::now(),
                );
                self.record_ghost_shell_request(req.request_id, client_id);
                info!(
                    request_id = req.request_id,
                    desktop_id = %req.desktop_id,
                    target_workspace = req.target_workspace,
                    target_output = ?req.target_output,
                    "dispatched tracked overview ghost launch to kylver-shell via kylver_shell_v1 v19"
                );
            }
            crate::shell_protocol::LaunchDesktopAppDispatch::Legacy => {
                self.record_ghost_launch_affinity(
                    (req.request_id, req.desktop_id),
                    (req.target_workspace, req.target_output),
                    Instant::now(),
                );
                self.finish_overview_launch(req.request_id, None);
                info!(
                    request_id = req.request_id,
                    desktop_id = %req.desktop_id,
                    target_workspace = req.target_workspace,
                    target_output = ?req.target_output,
                    "dispatched legacy overview ghost launch to kylver-shell via kylver_shell_v1 v6"
                );
            }
            crate::shell_protocol::LaunchDesktopAppDispatch::Disconnected => {
                self.execute_launch_desktop_app_fallback(&req);
            }
        }
    }
}

impl KylverState {
    fn raise_x11_window_if_present(&mut self, id: Option<WindowId>) {
        let Some(win_id) = id else {
            return;
        };
        let Some(ManagedWindow::X11(x11)) = self.windows.get(&win_id).cloned() else {
            return;
        };
        if let Some(xwm) = self.xwm.as_mut() {
            let _ = xwm.raise_window(&x11);
        }
    }

    fn focus_target_for_window(&self, id: Option<WindowId>) -> Option<FocusTarget> {
        let win = self.windows.get(&id?)?;
        match win {
            ManagedWindow::Wayland(toplevel) => {
                Some(FocusTarget::Wayland(toplevel.wl_surface().clone()))
            }
            ManagedWindow::X11(x11) => x11.wl_surface().map(|_| FocusTarget::X11(x11.clone())),
        }
    }

    fn execute_set_keyboard_focus(&mut self, id: Option<WindowId>) {
        if self.core.is_locked() {
            self.sync_lock_keyboard_focus();
            return;
        }
        self.raise_x11_window_if_present(id);
        if self.has_exclusive_keyboard_overlay() {
            self.sync_overlay_keyboard_focus();
            return;
        }
        let target = self.focus_target_for_window(id);
        let keyboard = self.keyboard.clone();
        if keyboard.is_grabbed() && keyboard.current_focus() != target {
            keyboard.unset_grab(self);
        }
        if self.pointer.current_focus() != target {
            self.deactivate_pointer_constraint();
        }
        let serial = SERIAL_COUNTER.next_serial();
        keyboard.set_focus(self, target, serial);
    }

    fn execute_close_window_effect(&mut self, id: WindowId) {
        self.record_overview_close_request(id, Instant::now());
        if !self.wake_stashed_toplevel_before_close(id) {
            return;
        }
        self.send_window_close_now(id);
    }

    fn execute_apply_dpms(&mut self, powered: bool, target: Option<OutputId>) {
        if !self.suppress_dpms_broadcast {
            if let Some(output_id) = target {
                if let Some(output_name) =
                    self.outputs.get(output_id).map(|out| out.info.name.clone())
                {
                    self.broadcast_dpms_if_changed(&output_name, powered);
                }
            } else {
                self.broadcast_untargeted_dpms(powered);
            }
        }
        debug!(
            powered,
            ?target,
            "applied Effect::ApplyDpms and synced v4 dpms_changed"
        );
        self.needs_redraw = true;
    }

    fn broadcast_untargeted_dpms(&mut self, powered: bool) {
        let output_names: Vec<String> = self
            .outputs
            .iter()
            .filter(|out| out.enabled)
            .map(|out| out.info.name.clone())
            .collect();
        if output_names.is_empty() {
            self.broadcast_dpms_if_changed("", powered);
        } else {
            for output_name in output_names {
                self.broadcast_dpms_if_changed(&output_name, powered);
            }
        }
    }

    fn log_shell_effect_skipped(&self, effect_name: &str) {
        if self.shell_ownership_mode == crate::ShellOwnershipMode::Disabled {
            static LOGGED_DISABLED_EFFECT: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            let reason = self
                .shell_disable_reason
                .map_or("disabled", kylver_tokens::ShellDisableReason::as_str);
            if !LOGGED_DISABLED_EFFECT.swap(true, std::sync::atomic::Ordering::Relaxed) {
                info!(
                    effect = effect_name,
                    reason, "ignoring shell-relayed effect because kylver-shell is disabled"
                );
            } else {
                debug!(
                    effect = effect_name,
                    reason, "ignoring shell-relayed effect because kylver-shell is disabled"
                );
            }
        } else {
            debug!(
                effect = effect_name,
                "ignoring shell-relayed effect while kylver-shell is not connected"
            );
        }
    }

    fn execute_audio_effect(&mut self, cmd: AudioAction) {
        if !self.shell.is_connected() {
            self.log_shell_effect_skipped("Audio");
            return;
        }
        match cmd {
            AudioAction::VolumeStep { delta_pct } => {
                let args_json = serde_json::json!([delta_pct]).to_string();
                self.shell
                    .send_hardware_command("audio", "volume-step", &args_json);
            }
            AudioAction::ToggleMute => {
                self.shell
                    .send_hardware_command("audio", "toggle-mute", "[]");
            }
            AudioAction::ToggleMicMute => {
                self.shell
                    .send_hardware_command("audio", "toggle-mic-mute", "[]");
            }
        }
    }

    fn execute_media_effect(&mut self, cmd: MediaAction) {
        if !self.shell.is_connected() {
            self.log_shell_effect_skipped("Media");
            return;
        }
        let action_tag = match cmd {
            MediaAction::PlayPause => "play-pause",
            MediaAction::Play => "play",
            MediaAction::Pause => "pause",
            MediaAction::Next => "next",
            MediaAction::Previous => "previous",
            MediaAction::Stop => "stop",
        };
        self.shell.send_hardware_command("media", action_tag, "[]");
    }

    fn execute_brightness_effect(&mut self, cmd: BrightnessAction) {
        if !self.shell.is_connected() {
            self.log_shell_effect_skipped("Brightness");
            return;
        }
        let BrightnessAction::Step { target, delta_pct } = cmd;
        let action_tag = match target {
            BrightnessTarget::Display => "display-step",
            BrightnessTarget::Keyboard => "kbd-step",
        };
        let args_json = serde_json::json!([delta_pct]).to_string();
        self.shell
            .send_hardware_command("brightness", action_tag, &args_json);
    }

    fn execute_notifications_effect(&mut self, cmd: NotificationAction) {
        if !self.shell.is_connected() {
            self.log_shell_effect_skipped("Notifications");
            return;
        }
        let action_tag = match cmd {
            NotificationAction::ToggleDnd => "toggle-dnd",
            NotificationAction::DismissLatest => "dismiss-latest",
            NotificationAction::DismissAll => "dismiss-all",
        };
        self.shell
            .send_hardware_command("notifications", action_tag, "[]");
    }

    fn execute_shell_ui_effect(&mut self, effect: Effect) {
        match effect {
            Effect::ToggleLauncher => {
                if self.shell.is_connected() {
                    self.shell.send_launcher_command("toggle", "");
                } else {
                    self.log_shell_effect_skipped("ToggleLauncher");
                }
            }
            Effect::ToggleBar => {
                if self.shell.is_connected() {
                    self.shell.send_bar_command("toggle");
                } else {
                    self.log_shell_effect_skipped("ToggleBar");
                }
            }
            Effect::OpenPowerMenu => {
                if self.shell.is_connected() {
                    self.shell
                        .send_hardware_command("luau-modal", "open", r#"["menu.power",{}]"#);
                } else {
                    self.log_shell_effect_skipped("OpenPowerMenu");
                }
            }
            Effect::ToggleHdrPopover {
                target_window,
                output,
            } => {
                if self.core.is_locked() {
                    debug!(
                        ?target_window,
                        ?output,
                        "ignoring ToggleHdrPopover while session is locked"
                    );
                    return;
                }
                if !self.shell.is_connected() {
                    self.log_shell_effect_skipped("ToggleHdrPopover");
                    return;
                }
                self.dispatch_hdr_popover_command("toggle", target_window, Some(output));
            }
            Effect::ToggleOutputHdr { output } => {
                if self.core.is_locked() {
                    return;
                }
                let Some((name, hdr_enabled)) = self
                    .outputs
                    .get(output)
                    .map(|m| (m.info.name.clone(), m.info.hdr_enabled))
                else {
                    return;
                };
                if let Err(err) = self.set_output_hdr_enabled(&name, !hdr_enabled) {
                    warn!(output = %name, error = %err, "failed to toggle output HDR");
                    self.queue_hdr_revert_error_if_missing(&name, err);
                }
                self.poll_hdr_runtime_events();
            }
            Effect::OpenShellModal {
                modal_id,
                args_json,
            } => {
                if !self.shell.is_connected() {
                    self.log_shell_effect_skipped("OpenShellModal");
                    return;
                }
                let payload_json = build_shell_modal_payload(&modal_id, args_json);
                self.shell
                    .send_hardware_command("luau-modal", "toggle", &payload_json);
            }
            Effect::Audio(cmd) => self.execute_audio_effect(cmd),
            Effect::Media(cmd) => self.execute_media_effect(cmd),
            Effect::Brightness(cmd) => self.execute_brightness_effect(cmd),
            Effect::Notifications(cmd) => self.execute_notifications_effect(cmd),
            other => debug_assert!(
                false,
                "unexpected Effect in execute_shell_ui_effect: {other:?}"
            ),
        }
    }

    fn execute_session_or_capture_effect(&mut self, effect: Effect) {
        match effect {
            Effect::OpenCaptureOverlay { mode } => {
                let parsed = match mode.as_deref() {
                    Some("video") => CaptureOverlayMode::Video,
                    _ => CaptureOverlayMode::Screenshot,
                };
                if let Err(err) =
                    self.execute_capture_action(CaptureAction::Overlay { mode: Some(parsed) })
                {
                    warn!(error = %err, "failed to open capture overlay");
                }
            }
            Effect::ToggleScreenRecording => {
                let _ = self.execute_capture_action(CaptureAction::RecordToggle {
                    target: CaptureTarget::FullScreen,
                    include_cursor: true,
                    audio: CaptureAudioMode::None,
                    fps: 60,
                });
            }
            Effect::OutputFocusChanged { output } => {
                let _ = self
                    .reconciler
                    .reconcile_with_animations(&self.core, 0.0, false);
                self.reanchor_unpinned_panels_to(output);
                self.sync_shell_exclusive_zone();
                self.needs_redraw = true;
            }
            Effect::WorkspacesMigrated { .. } => {
                self.sync_all_window_output_memberships();
                self.needs_redraw = true;
            }
            Effect::LockSession => {
                self.enforce_lock_entry_lockdown();
            }
            Effect::RespawnBuiltInLocker => {
                debug!("received Effect::RespawnBuiltInLocker");
                self.needs_redraw = true;
            }
            Effect::ApplyDpms { powered, target } => self.execute_apply_dpms(powered, target),
            Effect::ArmWakeKeySwallow => {
                self.pending_wake_key_swallow = true;
            }
            Effect::RequestSuspend => {
                self.pending_suspend_request = true;
            }
            Effect::CycleKeyboardLayout { delta } => {
                let snap = self.cycle_keyboard_layout(delta);
                debug!(
                    delta,
                    active_index = snap.active_index,
                    active_short_code = %snap.active_short_code,
                    "cycled active XKB keyboard layout"
                );
            }
            Effect::SetKeyboardLayoutIndex(index) => {
                if let Err(err) = self.set_keyboard_layout_index(index) {
                    warn!(index, error = %err, "failed to apply Effect::SetKeyboardLayoutIndex");
                }
            }
            other => debug_assert!(
                false,
                "unexpected Effect in execute_session_or_capture_effect: {other:?}"
            ),
        }
    }

    fn execute_window_or_app_effect(&mut self, effect: Effect, defer_resume_configure: bool) {
        match effect {
            Effect::ConfigureWindow {
                id,
                size,
                activated,
                tiled,
                fullscreen,
                maximized,
                suspended,
            } => self.execute_configure_window(&WindowConfigureSpec {
                id,
                size,
                activated,
                tiled,
                fullscreen,
                maximized,
                suspended,
            }),
            Effect::EvaluateWindowStashSuspend { id } => {
                self.evaluate_stash_suspend_for_window(id, Instant::now());
            }
            Effect::ResumeStashedWindow { id } => {
                self.execute_resume_stashed_window(id, defer_resume_configure);
            }
            Effect::LaunchDesktopApp {
                request_id,
                desktop_id,
                target_workspace,
                target_output,
            } => self.execute_launch_desktop_app(GhostLaunchRequest {
                request_id,
                desktop_id: &desktop_id,
                target_workspace,
                target_output,
            }),
            Effect::SetKeyboardFocus { id } => self.execute_set_keyboard_focus(id),
            Effect::CloseWindow { id } => self.execute_close_window_effect(id),
            Effect::SpawnProcess { program, args } => self.spawn_process_effect(&program, &args),
            Effect::QuitCompositor => {
                info!("executing QuitCompositor effect");
                let _ = self.notify_portal_session_ending();
                self.should_quit = true;
            }
            Effect::OpenSettings { page } => {
                if let crate::state::SettingsLaunchOutcome::Failed { reason } =
                    self.open_settings(page)
                {
                    warn!(error = %reason, "OpenSettings effect failed");
                }
            }
            Effect::OpenWallpaperPicker => {
                let _ = self.open_wallpaper_picker();
            }
            Effect::NextWallpaper => {
                if let Err(err) = self.cycle_wallpaper(1) {
                    debug!(error = %err, "NextWallpaper skipped");
                }
            }
            other => debug_assert!(
                false,
                "unexpected Effect in execute_window_or_app_effect: {other:?}"
            ),
        }
    }

    fn execute_effect(&mut self, effect: Effect, defer_resume_configure: bool) {
        match effect {
            effect @ (Effect::ConfigureWindow { .. }
            | Effect::EvaluateWindowStashSuspend { .. }
            | Effect::ResumeStashedWindow { .. }
            | Effect::LaunchDesktopApp { .. }
            | Effect::SetKeyboardFocus { .. }
            | Effect::CloseWindow { .. }
            | Effect::SpawnProcess { .. }
            | Effect::QuitCompositor
            | Effect::OpenSettings { .. }
            | Effect::OpenWallpaperPicker
            | Effect::NextWallpaper) => {
                self.execute_window_or_app_effect(effect, defer_resume_configure);
            }
            effect @ (Effect::OpenCaptureOverlay { .. }
            | Effect::ToggleScreenRecording
            | Effect::OutputFocusChanged { .. }
            | Effect::WorkspacesMigrated { .. }
            | Effect::LockSession
            | Effect::RespawnBuiltInLocker
            | Effect::ApplyDpms { .. }
            | Effect::ArmWakeKeySwallow
            | Effect::RequestSuspend
            | Effect::CycleKeyboardLayout { .. }
            | Effect::SetKeyboardLayoutIndex(_)) => {
                self.execute_session_or_capture_effect(effect);
            }
            effect @ (Effect::ToggleLauncher
            | Effect::ToggleBar
            | Effect::OpenPowerMenu
            | Effect::OpenShellModal { .. }
            | Effect::Audio(_)
            | Effect::Media(_)
            | Effect::Brightness(_)
            | Effect::Notifications(_)
            | Effect::ToggleHdrPopover { .. }
            | Effect::ToggleOutputHdr { .. }) => self.execute_shell_ui_effect(effect),
        }
    }
}
