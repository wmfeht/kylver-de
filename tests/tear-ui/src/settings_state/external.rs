// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::OutputSummary;
use kylver_services::{AudioMoveErrorCode, AudioStreamDirection, PipeWireSnapshot};
use kylver_settings::state::{AudioMoveIntent, AudioViewMode};

use super::{SettingsAction, SettingsApp};

struct DisplayMutation {
    drop_dp1: bool,
    add_hdmi: bool,
    toggle_hdr: bool,
    revert_secs: Option<u8>,
}

fn hotplug_hdmi_output() -> OutputSummary {
    OutputSummary {
        name: "HDMI-A-1".to_owned(),
        make: "LG".to_owned(),
        model: "OLED".to_owned(),
        serial: "HDMI-99".to_owned(),
        width: 3840,
        height: 2160,
        refresh_mhz: 120_000,
        scale_120: 180,
        x: 1920,
        y: 0,
        enabled: true,
        hdr_capable: true,
        hdr_enabled: true,
        hdr_active: true,
        ..OutputSummary::default()
    }
}

fn apply_hdr_flags(out: &mut OutputSummary, toggle_hdr: bool, revert_secs: Option<u8>) {
    if !out.hdr_capable {
        return;
    }
    if toggle_hdr {
        out.hdr_enabled = !out.hdr_enabled;
        out.hdr_active = out.hdr_enabled;
    }
    out.hdr_revert_remaining_secs = revert_secs;
}

impl SettingsApp {
    pub(super) fn apply_external_snapshots(&mut self, action: SettingsAction) {
        use SettingsAction::*;
        match action {
            AudioLoadFixture(_)
            | AudioBumpGeneration
            | AudioDropEndpoint { .. }
            | AudioMoveStream { .. }
            | AudioUndoMove
            | AudioSetDeferMove(_)
            | AudioSetFailNextMove(_)
            | AudioSetFailNextRemember(_)
            | AudioRetryRemember
            | AudioSelectView(_) => self.apply_audio_external(action),
            AudioVolumeMutePoll { flip_order, muted } => {
                self.audio_volume_mute_poll(flip_order, muted);
            }
            AudioNavigateRefreshesBeforeSeed => self.audio_navigate_refreshes_before_seed(),
            AudioEmptyNameWildcardRejected => self.audio_empty_name_wildcard_rejected(),
            AudioDeviceSocketKeyRestriction { single_sink } => {
                self.audio_device_socket_key_restriction(single_sink);
            }
            AudioSourceUnplugMidDrag => self.audio_source_unplug_mid_drag(),
            AppShortcutRecorderAndUnmodifiedKeys => {
                self.app_shortcut_recorder_and_unmodified_keys()
            }
            AppShortcutRevokePersistedOnly { fail_persist } => {
                self.app_shortcut_revoke_persisted_only(fail_persist);
            }
            KeybindsChangedFilterActiveHotkeys { with_active } => {
                self.keybinds_changed_filter_includes_active_hotkeys(with_active);
            }
            DwSeedFixture => self.dw_seed_fixture(),
            DwToggleCatalog => self.dw_toggle_catalog(),
            DwTogglePermissions => self.dw_toggle_permissions(),
            DwSetPauseAnimations(paused) => self.dw_set_pause_animations(paused),
            DwAddWidget(plugin_id) => self.dw_add_widget(&plugin_id),
            DwSetEnabled { id, enabled } => self.dw_set_enabled(&id, enabled),
            DwRemoveWidget(id) => self.dw_remove_widget(&id),
            DwMoveToOutput(id) => self.dw_move_to_output(&id),
            DwRetryWidget(id) => self.dw_retry_widget(&id),
            DwSetPermission {
                placement_id,
                rule_id,
                action,
            } => self.dw_set_permission(&placement_id, &rule_id, action),
            DwImportDivergenceAndClear => self.dw_import_divergence_and_clear(),
            DwInvalidPluginIds => self.dw_invalid_plugin_ids(),
            DwSearchRoutes => self.dw_search_routes(),
            other => self.apply_display_external(other),
        }
    }

    fn apply_audio_external(&mut self, action: SettingsAction) {
        use SettingsAction::*;
        match action {
            AudioLoadFixture(kind) => self.audio_load_fixture(kind),
            AudioBumpGeneration => {
                self.host.mutate_audio_snapshot(|pw| {
                    pw.routing.generation = pw.routing.generation.saturating_add(1);
                });
                self.update(|s| s.refresh_audio());
            }
            AudioDropEndpoint {
                drop_stream,
                drop_sink,
            } => self.audio_drop_endpoint(drop_stream, drop_sink),
            AudioMoveStream {
                stream_id,
                target_device_id,
                record,
            } => {
                let direction = if record {
                    AudioStreamDirection::Record
                } else {
                    AudioStreamDirection::Playback
                };
                self.update(|s| {
                    s.audio_move_stream(AudioMoveIntent {
                        stream_id,
                        direction,
                        target_device_id,
                    });
                });
            }
            AudioUndoMove => self.update(|s| s.audio_undo_last_move()),
            AudioSetDeferMove(defer) => self.host.set_audio_defer_move_confirmation(defer),
            AudioSetFailNextMove(fail) => {
                let err = fail.then(|| {
                    (
                        AudioMoveErrorCode::ExpectedRouteMismatch,
                        "stream moved concurrently".to_owned(),
                    )
                });
                self.host.set_audio_fail_next_move(err);
            }
            AudioSetFailNextRemember(fail) => {
                let err = fail.then(|| "route store unavailable".to_owned());
                self.host.set_audio_fail_next_remember(err);
            }
            AudioRetryRemember => self.update(|s| s.audio_retry_remember_routes()),
            AudioSelectView(mode) => {
                let view = match mode % 3 {
                    0 => AudioViewMode::Graph,
                    1 => AudioViewMode::List,
                    _ => AudioViewMode::Devices,
                };
                self.update(|s| s.audio_select_view(view));
            }
            _ => unreachable!("expected audio external action"),
        }
    }

    fn apply_display_external(&mut self, action: SettingsAction) {
        use SettingsAction::*;
        match action {
            DisplaySelect(connector) => self.update(|s| s.select_display(&connector)),
            DisplayMutateExternal {
                drop_dp1,
                add_hdmi,
                toggle_hdr,
                revert_secs,
            } => self.display_mutate_external(DisplayMutation {
                drop_dp1,
                add_hdmi,
                toggle_hdr,
                revert_secs,
            }),
            DisplayEditAndApply {
                scale_120,
                hdr_enabled,
                apply,
            } => self.display_edit_and_apply(scale_120, hdr_enabled, apply),
            DisplayKeepChanges => self.update(|s| s.keep_display_changes()),
            DisplayRevertChanges => self.update(|s| s.revert_display_changes()),
            DisplayIdentify(connector) => self.update(|s| s.identify_display(&connector)),
            DisplayBrightness {
                backlight,
                push_async_err,
                held,
            } => self.display_brightness(backlight, push_async_err, held),
            HdrStartCalibration {
                output,
                hdr_enabled,
            } => self.update(|s| s.start_hdr_calibration(&output, hdr_enabled)),
            HdrCancelCalibration => self.update(|s| s.cancel_hdr_calibration()),
            HdrRefresh => self.update(|s| s.refresh_hdr()),
            _ => unreachable!("expected display external action"),
        }
    }

    fn audio_load_fixture(&mut self, kind: u8) {
        let snap = match kind % 4 {
            0 => super::InMemorySettingsHost::routing_graph_fixture(),
            1 => super::InMemorySettingsHost::routing_list_fixture(),
            2 => super::InMemorySettingsHost::routing_devices_muted_fixture(),
            _ => PipeWireSnapshot {
                available: false,
                ..PipeWireSnapshot::default()
            },
        };
        self.host.set_audio_snapshot(snap);
        self.update(|s| s.refresh_audio());
    }

    fn audio_drop_endpoint(&mut self, drop_stream: Option<u32>, drop_sink: Option<u32>) {
        self.host.mutate_audio_snapshot(|pw| {
            if let Some(sid) = drop_stream {
                pw.streams.retain(|s| s.id != sid);
                pw.routing.stream_meta.remove(&sid);
                pw.routing
                    .links
                    .retain(|l| l.output_node_id != sid && l.input_node_id != sid);
            }
            if let Some(did) = drop_sink {
                pw.sinks.retain(|d| d.id != did);
                pw.routing.device_meta.remove(&did);
                pw.routing
                    .links
                    .retain(|l| l.output_node_id != did && l.input_node_id != did);
            }
        });
        self.update(|s| s.refresh_audio());
    }

    fn display_mutate_external(&mut self, mutation: DisplayMutation) {
        self.host.mutate_displays(|d| {
            if mutation.drop_dp1 {
                d.outputs.retain(|o| o.name != "DP-1");
            }
            let has_hdmi = d.outputs.iter().any(|o| o.name == "HDMI-A-1");
            if mutation.add_hdmi && !has_hdmi {
                d.outputs.push(hotplug_hdmi_output());
            } else if !mutation.add_hdmi {
                d.outputs.retain(|o| o.name != "HDMI-A-1");
            }
            for out in &mut d.outputs {
                apply_hdr_flags(out, mutation.toggle_hdr, mutation.revert_secs);
            }
        });
        self.update(|s| s.refresh_displays());
    }

    fn display_edit_and_apply(&mut self, scale_120: u32, hdr_enabled: bool, apply: bool) {
        self.update(|s| {
            if let Some(target) = s.selected_display_connector.clone() {
                s.update_display_draft(&target, |o| {
                    o.scale_120 = scale_120;
                    if o.hdr_capable {
                        o.hdr_enabled = hdr_enabled;
                    }
                });
            }
            if apply {
                s.apply_display_draft();
            }
        });
    }

    fn display_brightness(&mut self, backlight: u32, push_async_err: bool, held: bool) {
        self.host.set_brightness_held(None, held);
        if push_async_err {
            self.host
                .push_async_brightness_error(None, "ddc timeout".to_owned());
        }
        self.update(|s| {
            s.set_display_backlight(backlight);
            s.refresh_displays();
        });
    }
}
