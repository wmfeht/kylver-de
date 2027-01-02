// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_protocol::ipc::HdrPopoverStateSnapshot;
use kylver_shell_core::{HDR_POPOVER_SURFACE_ID, PanelDriver, SurfaceContext};
use rune::{Key, KeyEvent, Mods};

use super::{OverlayAction, OverlayApp};

fn hdr_snapshot_payload(kind: u8) -> String {
    match kind % 4 {
        0 => serde_json::to_string(&HdrPopoverStateSnapshot {
            target_window_id: Some(101),
            target_window_title: "HDR Player".to_owned(),
            target_app_id: "mpv".to_owned(),
            target_content_is_hdr: true,
            output_name: "DP-1".to_owned(),
            output_hdr_capable: true,
            output_hdr_enabled: true,
            output_hdr_active: true,
            output_effective_peak_nits: 1000,
            ..HdrPopoverStateSnapshot::default()
        })
        .unwrap_or_default(),
        1 => serde_json::to_string(&HdrPopoverStateSnapshot {
            target_window_id: Some(102),
            target_window_title: "Browser".to_owned(),
            target_app_id: "firefox".to_owned(),
            target_content_is_hdr: false,
            output_name: "DP-1".to_owned(),
            output_hdr_capable: true,
            output_hdr_enabled: true,
            output_hdr_active: true,
            output_effective_peak_nits: 800,
            ..HdrPopoverStateSnapshot::default()
        })
        .unwrap_or_default(),
        2 => serde_json::to_string(&HdrPopoverStateSnapshot {
            target_window_id: None,
            output_name: "DP-1".to_owned(),
            output_hdr_capable: true,
            output_hdr_enabled: false,
            output_hdr_active: false,
            ..HdrPopoverStateSnapshot::default()
        })
        .unwrap_or_default(),
        _ => "{invalid-json".to_owned(),
    }
}

impl OverlayApp {
    pub(super) fn apply_hdr(&mut self, action: OverlayAction) {
        use OverlayAction::*;
        match action {
            HdrOpen { window_id, output } => {
                let id_arg = window_id.map_or_else(|| "0".to_owned(), |id| id.to_string());
                let _ = self
                    .hdr
                    .on_command("open", &[id_arg, output], &self.hdr_dispatcher);
            }
            HdrSnapshot(kind) => {
                let _ = self.hdr.on_command(
                    "snapshot",
                    &[hdr_snapshot_payload(kind)],
                    &self.hdr_dispatcher,
                );
            }
            HdrRevertPending {
                output,
                secs,
                error,
            } => {
                let mut args = vec![output, secs.to_string()];
                if let Some(err) = error {
                    args.push(err);
                }
                let _ = self
                    .hdr
                    .on_command("revert-pending", &args, &self.hdr_dispatcher);
            }
            HdrContext { light, transparent } => {
                let mut snap = crate::start_menu::blank_shell_snapshot();
                snap.theme.tokens = if light {
                    kylver_tokens::kylver_light()
                } else {
                    kylver_tokens::SemanticTokens::dark_default()
                };
                snap.theme.tokens.transparency.enabled = Some(transparent);
                let ctx = SurfaceContext::new(
                    HDR_POPOVER_SURFACE_ID,
                    Arc::new(snap),
                    None,
                    (1920.0, 1080.0),
                    1.0,
                    self.hdr.is_visible(),
                );
                self.hdr.on_context(&ctx);
            }
            HdrSetVisible(vis) => {
                self.hdr.set_viewport((1920.0, 1080.0), 1.0);
                self.hdr.set_visible(vis);
            }
            HdrKey(code) => self.send_hdr_key(code),
            HdrStepFrame => self.step_hdr_frame(),
            _ => unreachable!("expected hdr popover action"),
        }
    }

    fn send_hdr_key(&mut self, code: u8) {
        let (key, pressed) = match code % 6 {
            0 => (Key::Tab, true),
            1 => (Key::Down, true),
            2 => (Key::Right, true),
            3 => (Key::Text(" ".to_owned()), true),
            4 => (Key::Text(" ".to_owned()), false),
            _ => (Key::Escape, true),
        };
        let ev = KeyEvent {
            key,
            mods: Mods::default(),
        };
        let _ = self.hdr.on_key(ev, pressed, false, &self.hdr_dispatcher);
    }

    fn step_hdr_frame(&mut self) {
        match self.hdr.step_frame(0.016, &self.hdr_dispatcher) {
            Ok(Some(meta)) => {
                if meta.frame_seq <= self.hdr_last_seq {
                    self.invariant_err = Some((
                        "hdr-popover-frame-seq-monotonic".to_owned(),
                        format!(
                            "frame_seq {} did not advance past {}",
                            meta.frame_seq, self.hdr_last_seq
                        ),
                    ));
                }
                self.hdr_last_seq = meta.frame_seq;
                self.hdr.on_frame_done(meta.slot_idx, meta.frame_seq);
            }
            Ok(None) => {}
            Err(err) => {
                self.invariant_err = Some((
                    "hdr-popover-step-frame-ok".to_owned(),
                    format!("HdrPopoverSurface::step_frame failed: {err}"),
                ));
            }
        }
    }
}
