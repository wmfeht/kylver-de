// SPDX-License-Identifier: MIT

//! Modal, popout, tooltip and capture actions.

use std::time::Instant;

use crate::luau_host::{LUAU_MODAL_SURFACE_ID, LUAU_PANEL_SURFACE_ID};
use crate::surface::{CAPTURE_OVERLAY_SURFACE_ID, ShellAction, ShellDispatcher};

use super::panels::guard_panel_call;
use super::transport::HostTransport;
use super::{HostRuntime, ShowTooltipParams};

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn overlay_action(&mut self, action: ShellAction) {
        match action {
            ShellAction::ShowTooltip {
                owner,
                text,
                anchor_rect,
                monitor_name,
                monitor_global_id,
                is_panel,
            } => {
                self.handle_show_tooltip_at(
                    ShowTooltipParams {
                        owner,
                        text,
                        anchor_rect,
                        monitor_name,
                        monitor_global_id,
                        is_panel,
                    },
                    Instant::now(),
                );
            }
            ShellAction::SyncBarTooltip {
                owner,
                text,
                monitor_global_id,
            } => {
                let (changed, cmd) = self.tooltips.sync_owner_texts_for_surface(
                    monitor_global_id,
                    false,
                    &[(owner, text)],
                    Instant::now(),
                );
                if changed {
                    self.apply_tooltip_command(cmd);
                }
            }
            ShellAction::HideTooltip { owner } => {
                self.handle_hide_tooltip_at(owner, Instant::now());
            }
            ShellAction::OpenCaptureOverlay(mode) => {
                let args_json = mode
                    .map(|m| serde_json::json!({ "mode": m }).to_string())
                    .unwrap_or_else(|| "{}".to_owned());
                self.handle_capture_command("overlay", &args_json);
            }
            ShellAction::CloseCaptureOverlay => {
                self.handle_capture_command("close-overlay", "{}");
            }
            ShellAction::CaptureRequest { action, args_json } => {
                self.wayland.capture_request(&action, &args_json);
            }
            _ => unreachable!("only overlay actions are routed here"),
        }
    }

    pub(super) fn dismiss_popout(&mut self) {
        let _ = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .dismiss();
        self.set_panel_visibility(LUAU_PANEL_SURFACE_ID, false);
        self.refresh_bar_popout_owners();
    }

    pub(super) fn open_modal(&mut self, modal_id: String, args: serde_json::Value) {
        if !self.panels.contains_key(LUAU_MODAL_SURFACE_ID) {
            tracing::warn!(
                target: super::LOG_TARGET,
                modal_id = %modal_id,
                "cannot open Luau modal: luau-modal surface is not mounted"
            );
            return;
        }
        self.dismiss_overlays_for_modal();
        let args_json = if args.is_null() {
            "{}".to_owned()
        } else {
            args.to_string()
        };
        let cmd_args = vec![modal_id.clone(), args_json];
        let (queued_tx, queued_rx) = std::sync::mpsc::channel();
        let local_dispatcher = ShellDispatcher::from_mpsc(queued_tx);
        let open_result = self.panels.get_mut(LUAU_MODAL_SURFACE_ID).map(|panel| {
            guard_panel_call(LUAU_MODAL_SURFACE_ID, "on_command(open)", || {
                panel
                    .driver
                    .on_command("open", &cmd_args, &local_dispatcher)
            })
        });
        drop(local_dispatcher);
        match open_result {
            Some(Some(Ok(val))) => {
                while let Ok(queued_action) = queued_rx.try_recv() {
                    self.handle_action(queued_action);
                }
                let should_show =
                    val.get("visible").and_then(serde_json::Value::as_bool) != Some(false);
                if should_show
                    && !self
                        .panels
                        .get(LUAU_MODAL_SURFACE_ID)
                        .is_some_and(|p| p.driver.is_visible())
                {
                    self.set_panel_visibility(LUAU_MODAL_SURFACE_ID, true);
                }
            }
            Some(Some(Err(err))) => {
                tracing::warn!(
                    target: super::LOG_TARGET,
                    modal_id = %modal_id,
                    error = %err,
                    "failed to open Luau modal"
                );
            }
            Some(None) => {
                self.recover_from_panel_panic(LUAU_MODAL_SURFACE_ID);
            }
            None => {}
        }
    }

    pub(super) fn handle_capture_command(&mut self, action: &str, args_json: &str) {
        match action {
            "overlay" | "show" | "open" => {
                // Keep any open Start Menu (`launcher`), bar popout (`luau-panel`), or modal
                // (`luau-modal`) visible beneath `capture-overlay` so users can screenshot or
                // record them. The compositor stacks `capture-overlay` strictly above all other
                // shell panels for rendering, pointer hit-testing, and exclusive keyboard focus,
                // while excluding `capture-overlay` itself from captured frames.
                self.held_repeat = None;
                // Dismiss hdr-popover so its exclusive keyboard grab and A/B bypass never clash
                // with capture selection.
                self.dismiss_hdr_popover();

                let mode = serde_json::from_str::<serde_json::Value>(args_json)
                    .ok()
                    .and_then(|v| {
                        v.get("mode")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| "screenshot".to_owned());
                if let Some(panel) = self.panels.get_mut(CAPTURE_OVERLAY_SURFACE_ID) {
                    let _ =
                        guard_panel_call(CAPTURE_OVERLAY_SURFACE_ID, "on_command(show)", || {
                            let _ = panel.driver.on_command("show", &[mode], &self.dispatcher);
                        });
                }
                self.set_panel_visibility(CAPTURE_OVERLAY_SURFACE_ID, true);
            }
            "close-overlay" | "close" | "hide" => {
                self.set_panel_visibility(CAPTURE_OVERLAY_SURFACE_ID, false);
                if let Some(panel) = self.panels.get_mut(CAPTURE_OVERLAY_SURFACE_ID) {
                    let _ =
                        guard_panel_call(CAPTURE_OVERLAY_SURFACE_ID, "on_command(close)", || {
                            let _ = panel.driver.on_command("close", &[], &self.dispatcher);
                        });
                }
            }
            _ => {}
        }
    }
}
