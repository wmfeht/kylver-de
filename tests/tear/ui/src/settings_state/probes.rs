// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_protocol::ipc::{AppHotkeySource, AppHotkeySummary};
use kylver_services::{AudioDevice, AudioDeviceIdentity, AudioStreamDirection, ObservedRoute};
use kylver_settings::state::{ActiveAudioWireDrag, AudioStableOrder, AudioViewMode};
use kylver_settings::{InMemorySettingsHost, KeybindFilter, KylverSettingsHost, SettingsPage};
use rune::{Key, KeyEvent};

use super::SettingsApp;

impl SettingsApp {
    pub(super) fn audio_volume_mute_poll(&mut self, flip_order: bool, muted: bool) {
        self.host
            .set_audio_snapshot(InMemorySettingsHost::routing_graph_fixture());
        self.update(|s| {
            s.search_query.clear();
            s.audio_routing.filter_query.clear();
            s.audio_routing.pending_moves.clear();
            s.audio_routing.feedback = None;
            s.navigate_to(SettingsPage::Audio);
            s.audio_select_view(AudioViewMode::Graph);
            s.refresh_audio();
            if let Some(mut handle) = s.audio.stream_handle(61) {
                handle.object_serial = Some(999_999);
                s.audio_routing.drag = Some(ActiveAudioWireDrag {
                    stream: handle,
                    direction: AudioStreamDirection::Playback,
                    entry_id: "call-72-61".to_owned(),
                    app_label: "Discord".to_owned(),
                    source_socket_key: "audio-socket-out-61".to_owned(),
                    current_device_id: Some(41),
                    start_window: [0.0, 0.0],
                    pointer_window: [10.0, 10.0],
                    dragging: true,
                    snapped_device_id: Some(42),
                });
            }
            if !flip_order {
                s.audio.sinks.reverse();
            }
        });
        let (sink_ids_before, routing_before, drag_before) = self.rt.inspect_state(|s| {
            (
                s.audio.sinks.iter().map(|d| d.id).collect::<Vec<_>>(),
                s.audio.routing.clone(),
                s.audio_routing.drag.clone(),
            )
        });
        self.host.mutate_audio_snapshot(|pw| {
            if let Some(sink) = pw.sinks.iter_mut().find(|d| d.id == 41) {
                sink.volume = 0.37;
                sink.volume_pct = 37;
                sink.muted = muted;
            }
            if let Some(stream) = pw.streams.iter_mut().find(|st| st.id == 61) {
                stream.volume = 0.62;
                stream.volume_pct = 62;
                stream.muted = muted;
            }
            pw.sinks.reverse();
        });
        let mut polled = false;
        self.update(|s| {
            polled = s.refresh_active_hardware_page();
        });
        let second_polled = self.rt.inspect_state(|s| s.refresh_active_hardware_page());
        let ok = self.rt.inspect_state(|s| {
            let sink_ids_after: Vec<u32> = s.audio.sinks.iter().map(|d| d.id).collect();
            let sink_41 = s.audio.sinks.iter().find(|d| d.id == 41);
            let stream_61 = s.audio.streams.iter().find(|st| st.id == 61);
            polled
                && !second_polled
                && sink_ids_after == sink_ids_before
                && s.audio.routing == routing_before
                && s.audio_routing.drag == drag_before
                && sink_41.is_some_and(|d| d.muted == muted && d.volume_pct == 37)
                && stream_61.is_some_and(|st| st.muted == muted && st.volume_pct == 62)
        });
        self.update(|s| s.audio_routing.drag = None);
        if !ok {
            self.invariant_err = Some((
                "audio-volume-mute-poll-no-reconcile".to_owned(),
                format!(
                    "volume/mute poll (flip_order={flip_order}, muted={muted}) reordered or reconciled routing/drag state"
                ),
            ));
        }
    }

    pub(super) fn audio_navigate_refreshes_before_seed(&mut self) {
        self.update(|s| s.navigate_to(SettingsPage::Appearance));
        self.host
            .set_audio_snapshot(InMemorySettingsHost::routing_graph_fixture());
        self.host.mutate_audio_snapshot(|pw| {
            let mut usb = pw.sinks[1].clone();
            usb.id = 30;
            usb.name = "alsa_output.usb".to_owned();
            usb.description = "USB DAC".to_owned();
            pw.sinks.push(usb);
            pw.routing.device_meta.insert(
                30,
                AudioDeviceIdentity {
                    object_serial: Some(300),
                    device_key: "alsa_output.usb".to_owned(),
                    port_key: Some("USB".to_owned()),
                    can_test_sound: true,
                },
            );
            pw.sinks.reverse();
        });
        self.update(|s| s.navigate_to(SettingsPage::Audio));
        let sink_ids = self
            .rt
            .inspect_state(|s| s.audio.sinks.iter().map(|d| d.id).collect::<Vec<_>>());
        if sink_ids != vec![30, 41, 42] {
            self.invariant_err = Some((
                "audio-nav-refreshes-before-seed".to_owned(),
                format!("expected [30, 41, 42] on navigate to Audio, got {sink_ids:?}"),
            ));
        }
    }

    pub(super) fn audio_empty_name_wildcard_rejected(&mut self) {
        let mut order = AudioStableOrder::default();
        let named_dev = |id: u32, name: &str| AudioDevice {
            id,
            name: name.to_owned(),
            description: name.to_owned(),
            volume: 1.0,
            volume_pct: 100,
            muted: false,
            is_default: false,
            active_port: None,
            profile: None,
            state: "running".to_owned(),
        };
        let mut sinks = vec![named_dev(41, "sink.named"), named_dev(42, "sink.other")];
        let mut sources = Vec::new();
        let mut dm = BTreeMap::new();
        dm.insert(
            41,
            AudioDeviceIdentity {
                object_serial: Some(410),
                device_key: "sink.named".to_owned(),
                port_key: None,
                can_test_sound: true,
            },
        );
        dm.insert(
            42,
            AudioDeviceIdentity {
                object_serial: Some(420),
                device_key: "sink.other".to_owned(),
                port_key: None,
                can_test_sound: true,
            },
        );
        order.reconcile_devices(&mut sinks, &mut sources, &dm);

        let mut recycled = vec![named_dev(42, "sink.other"), named_dev(41, "")];
        let mut dm_recycled = BTreeMap::new();
        dm_recycled.insert(42, dm[&42].clone());
        let needs_reconcile = order.devices_need_reconcile(&recycled, &sources, &dm_recycled);
        order.reconcile_devices(&mut recycled, &mut sources, &dm_recycled);
        let ids: Vec<u32> = recycled.iter().map(|d| d.id).collect();
        if !needs_reconcile || ids != vec![42, 41] {
            self.invariant_err = Some((
                "audio-empty-key-no-wildcard".to_owned(),
                format!(
                    "empty key stole slot on recycled id: needs_reconcile={needs_reconcile} ids={ids:?}"
                ),
            ));
        }
    }

    pub(super) fn audio_device_socket_key_restriction(&mut self, single_sink: bool) {
        self.host
            .set_audio_snapshot(InMemorySettingsHost::routing_graph_fixture());
        self.host.mutate_audio_snapshot(|pw| {
            if single_sink {
                pw.sinks.retain(|d| d.id == 41);
                pw.routing.device_meta.remove(&42);
            } else {
                pw.routing.capabilities.stream_routing = false;
            }
        });
        self.update(|s| {
            s.search_query.clear();
            s.audio_routing.filter_query.clear();
            s.audio_routing.pending_moves.clear();
            s.navigate_to(SettingsPage::Audio);
            s.audio_select_view(AudioViewMode::Graph);
            s.refresh_audio();
            s.audio_routing.keyboard_wire_origin = None;
        });
        self.rt.runtime_mut().set_viewport((1280.0, 900.0), 1.0);
        self.rt.runtime_mut().frame(0.016);
        let has_socket = self
            .rt
            .runtime()
            .elements()
            .iter()
            .any(|el| el.key.as_deref() == Some("audio-device-socket-41"));
        if !has_socket {
            self.rt
                .runtime_mut()
                .set_viewport((super::SETTINGS_WIDTH, super::SETTINGS_HEIGHT), 1.0);
            self.invariant_err = Some((
                "audio-device-socket-present".to_owned(),
                "audio-device-socket-41 missing in Graph view".to_owned(),
            ));
            return;
        }
        for key in [Key::Enter, Key::Text(" ".to_owned())] {
            self.update_with_tx(|_, tx| {
                tx.focus("audio-device-socket-41", true);
            });
            self.rt.runtime_mut().frame(0.016);
            let _ = self.rt.key_event(KeyEvent::from(key.clone()), true, false);
            self.rt.runtime_mut().frame(0.016);
            let _ = self.rt.key_event(KeyEvent::from(key.clone()), false, false);
            self.rt.runtime_mut().frame(0.016);
            let origin = self
                .rt
                .inspect_state(|s| s.audio_routing.keyboard_wire_origin.clone());
            if origin.is_some() {
                self.rt
                    .runtime_mut()
                    .set_viewport((super::SETTINGS_WIDTH, super::SETTINGS_HEIGHT), 1.0);
                self.invariant_err = Some((
                    "audio-restricted-socket-no-origin".to_owned(),
                    format!(
                        "restricted device socket latched origin {origin:?} on {key:?} (single_sink={single_sink})"
                    ),
                ));
                return;
            }
        }
        self.rt
            .runtime_mut()
            .set_viewport((super::SETTINGS_WIDTH, super::SETTINGS_HEIGHT), 1.0);
        self.rt.mark_dirty();
    }

    pub(super) fn audio_source_unplug_mid_drag(&mut self) {
        self.host
            .set_audio_snapshot(InMemorySettingsHost::routing_graph_fixture());
        self.update(|s| {
            s.search_query.clear();
            s.audio_routing.filter_query.clear();
            s.audio_routing.pending_moves.clear();
            s.audio_routing.feedback = None;
            s.audio_routing.drag = None;
            s.navigate_to(SettingsPage::Audio);
            s.audio_select_view(AudioViewMode::Graph);
            s.refresh_audio();
            if let Some(handle) = s.audio.stream_handle(61) {
                s.audio_routing.drag = Some(ActiveAudioWireDrag {
                    stream: handle,
                    direction: AudioStreamDirection::Playback,
                    entry_id: "call-72-61".to_owned(),
                    app_label: "Discord".to_owned(),
                    source_socket_key: "audio-device-socket-41".to_owned(),
                    current_device_id: Some(41),
                    start_window: [800.0, 100.0],
                    pointer_window: [840.0, 160.0],
                    dragging: true,
                    snapped_device_id: Some(42),
                });
            }
        });
        self.rt.runtime_mut().set_viewport((1280.0, 900.0), 1.0);
        self.rt.runtime_mut().frame(0.016);
        self.host.mutate_audio_snapshot(|pw| {
            if let Some(meta) = pw.routing.stream_meta.get_mut(&61) {
                meta.observed_route = ObservedRoute::Direct {
                    device_id: 42,
                    device_serial: Some(420),
                };
            }
        });
        self.update(|s| s.refresh_audio());
        let moved_ok = self.rt.inspect_state(|s| {
            s.audio_routing
                .drag
                .as_ref()
                .is_some_and(|d| d.current_device_id == Some(42) && d.snapped_device_id.is_none())
        });
        if !moved_ok {
            self.rt
                .runtime_mut()
                .set_viewport((super::SETTINGS_WIDTH, super::SETTINGS_HEIGHT), 1.0);
            self.invariant_err = Some((
                "audio-drag-tracks-external-move".to_owned(),
                "drag did not update current_device_id or clear snapped_device_id after external move".to_owned(),
            ));
            return;
        }
        self.host.mutate_audio_snapshot(|pw| {
            pw.sinks.retain(|d| d.id != 41);
            pw.routing.device_meta.remove(&41);
        });
        self.update(|s| s.refresh_audio());
        self.rt.runtime_mut().frame(0.016);
        self.rt.runtime_mut().frame(0.016);
        let focused_after_2: Vec<_> = self
            .rt
            .runtime()
            .elements()
            .into_iter()
            .filter(|el| el.focused)
            .map(|el| el.key)
            .collect();
        self.rt.runtime_mut().frame(0.016);
        self.rt.runtime_mut().frame(0.016);
        let focused_fallback = self
            .rt
            .runtime()
            .elements()
            .iter()
            .any(|el| el.focused && el.key.as_deref() == Some("audio-socket-out-61"));
        let modal_open = self
            .rt
            .inspect_state(|s| s.display_revert_pending.is_some() || s.confirm_reset_all);
        let unplugged_ok = self.rt.inspect_state(|s| {
            s.audio_routing.drag.is_none()
                && s.audio_routing.feedback.as_ref().is_some_and(|fb| {
                    fb.is_error && fb.message.contains("Source device disconnected")
                })
        });
        if !unplugged_ok || (!modal_open && !focused_fallback) {
            let els = self.rt.runtime().elements();
            let focused_keys: Vec<_> = els
                .iter()
                .filter(|el| el.focused)
                .map(|el| (el.key.clone(), el.exiting))
                .collect();
            let socket_61: Vec<_> = els
                .iter()
                .filter(|el| el.key.as_deref() == Some("audio-socket-out-61"))
                .map(|el| (el.focusable, el.focused, el.exiting))
                .collect();
            self.invariant_err = Some((
                "audio-source-unplug-clears-drag".to_owned(),
                format!(
                    "unplugged_ok={unplugged_ok} modal_open={modal_open} focused_fallback={focused_fallback} after_2={focused_after_2:?} focused={focused_keys:?} socket_61={socket_61:?}"
                ),
            ));
        }
        self.rt
            .runtime_mut()
            .set_viewport((super::SETTINGS_WIDTH, super::SETTINGS_HEIGHT), 1.0);
        self.rt.mark_dirty();
    }

    pub(super) fn app_shortcut_recorder_and_unmodified_keys(&mut self) {
        let mut cfg = kylver_tokens::AppShortcutsConfig::default();
        cfg.upsert_shortcut(
            "com.example.App",
            "ptt",
            "Push to Talk".to_owned(),
            "CTRL+m".to_owned(),
            true,
        );
        self.host.set_app_shortcuts_config(cfg);
        self.update(|s| {
            s.navigate_to(SettingsPage::Keybinds);
            s.reload_all();
            s.start_recording_app_shortcut("com.example.App", "ptt");
        });
        let cleared_by_kb = self.rt.inspect_state(|s| {
            let started = s.recording_app_shortcut.is_some();
            s.start_recording_keybind("launcher.toggle");
            started && s.recording_app_shortcut.is_none()
        });
        if !cleared_by_kb {
            self.invariant_err = Some((
                "app-shortcut-cleared-by-keybind-record".to_owned(),
                "start_recording_keybind did not clear recording_app_shortcut".to_owned(),
            ));
            return;
        }
        let cleared_by_search = self.rt.inspect_state(|s| {
            s.start_recording_app_shortcut("com.example.App", "ptt");
            let started = s.recording_app_shortcut.is_some();
            s.start_recording_keybind_search();
            started && s.recording_app_shortcut.is_none()
        });
        if !cleared_by_search {
            self.invariant_err = Some((
                "app-shortcut-cleared-by-search-record".to_owned(),
                "start_recording_keybind_search did not clear recording_app_shortcut".to_owned(),
            ));
            return;
        }
        self.update(|s| {
            s.clear_keybind_filters();
            s.search_query.clear();
            s.start_recording_app_shortcut("com.example.App", "ptt");
        });
        for key in [Key::Enter, Key::Tab, Key::Backspace] {
            let ok = self.rt.update_state(|s, tx| {
                s.status_banner = None;
                let handled = s.handle_key(&KeyEvent::from(key.clone()), tx);
                let intact = s.recording_app_shortcut.is_some()
                    && s.status_banner
                        .as_deref()
                        .is_some_and(|m| m.contains("requires Ctrl, Alt, or Super"))
                    && s.app_shortcuts
                        .get("com.example.App", "ptt")
                        .is_some_and(|sc| sc.trigger == "CTRL+m");
                handled && intact
            });
            if !ok {
                self.invariant_err = Some((
                    "app-shortcut-rejects-unmodified-nav-key".to_owned(),
                    format!("unmodified {key:?} was not rejected during app shortcut recording"),
                ));
                return;
            }
        }
        self.update(|s| {
            s.navigate_to(SettingsPage::Appearance);
        });
        let nav_cleared = self.rt.update_state(|s, tx| {
            let cleared = s.recording_app_shortcut.is_none();
            let mut no_hijack = true;
            for ev in [
                KeyEvent::from(Key::Enter),
                KeyEvent {
                    key: Key::Text("z".to_owned()),
                    mods: rune::Mods {
                        ctrl: true,
                        shift: true,
                        ..rune::Mods::default()
                    },
                },
            ] {
                s.status_banner = None;
                let handled = s.handle_key(&ev, tx);
                let intact = s.status_banner.is_none()
                    && s.app_shortcuts
                        .get("com.example.App", "ptt")
                        .is_some_and(|sc| sc.trigger == "CTRL+m");
                no_hijack &= !handled && intact;
            }
            cleared && no_hijack
        });
        if !nav_cleared {
            self.invariant_err = Some((
                "app-shortcut-cleared-by-navigate".to_owned(),
                "navigate_to did not clear recording_app_shortcut or stop key hijack".to_owned(),
            ));
            return;
        }
        self.update(|s| s.cancel_recording_keybind());
    }

    pub(super) fn app_shortcut_revoke_persisted_only(&mut self, fail_persist: bool) {
        let mut cfg = kylver_tokens::AppShortcutsConfig::default();
        cfg.upsert_shortcut(
            "com.example.App",
            "ptt",
            "Push to Talk".to_owned(),
            "CTRL+m".to_owned(),
            true,
        );
        self.host.set_app_shortcuts_config(cfg);
        self.host.set_active_app_hotkeys(vec![
            AppHotkeySummary {
                id: 11,
                source: AppHotkeySource::Portal,
                app_id: "com.example.App".to_owned(),
                shortcut_id: "ptt".to_owned(),
                description: "Push to Talk".to_owned(),
                trigger: "CTRL+m".to_owned(),
                conflict: None,
            },
            AppHotkeySummary {
                id: 12,
                source: AppHotkeySource::Portal,
                app_id: "com.example.App".to_owned(),
                shortcut_id: "ptt".to_owned(),
                description: "Push to Talk".to_owned(),
                trigger: "CTRL+m".to_owned(),
                conflict: None,
            },
            AppHotkeySummary {
                id: 99,
                source: AppHotkeySource::XxHotkey,
                app_id: "com.example.App".to_owned(),
                shortcut_id: "ptt".to_owned(),
                description: "Push to Talk".to_owned(),
                trigger: "BTN_EXTRA".to_owned(),
                conflict: None,
            },
        ]);
        self.shortcut_host.set_fail_app_shortcut_save(fail_persist);
        let saved_cfg = self.host.app_shortcuts_config();
        let active_hotkeys = self.host.active_app_hotkeys();
        self.update(|s| {
            s.navigate_to(SettingsPage::Keybinds);
            s.app_shortcuts = saved_cfg;
            s.active_app_hotkeys = active_hotkeys;
            s.revoke_saved_app_shortcut("com.example.App", "ptt");
        });
        self.shortcut_host.set_fail_app_shortcut_save(false);

        let host_ids: Vec<u64> = self
            .host
            .active_app_hotkeys()
            .into_iter()
            .map(|h| h.id)
            .collect();
        let saved_empty = self.rt.inspect_state(|s| s.app_shortcuts.apps.is_empty());
        if fail_persist {
            if saved_empty || host_ids != vec![11, 12, 99] {
                self.invariant_err = Some((
                    "revoke-app-shortcut-waits-for-persist".to_owned(),
                    format!(
                        "persist failure still revoked or dropped shortcut: saved_empty={saved_empty} host_ids={host_ids:?}"
                    ),
                ));
            }
        } else if !saved_empty || host_ids != vec![99] {
            self.invariant_err = Some((
                "revoke-app-shortcut-clears-all-portal-ids".to_owned(),
                format!(
                    "expected saved empty and only XxHotkey id 99 remaining, got saved_empty={saved_empty} host_ids={host_ids:?}"
                ),
            ));
        }
    }

    pub(super) fn keybinds_changed_filter_includes_active_hotkeys(&mut self, with_active: bool) {
        self.host
            .set_app_shortcuts_config(kylver_tokens::AppShortcutsConfig::default());
        let hotkeys = if with_active {
            vec![AppHotkeySummary {
                id: 99,
                source: AppHotkeySource::XxHotkey,
                app_id: "com.example.Live".to_owned(),
                shortcut_id: "live".to_owned(),
                description: "Live".to_owned(),
                trigger: "BTN_EXTRA".to_owned(),
                conflict: None,
            }]
        } else {
            Vec::new()
        };
        self.host.set_active_app_hotkeys(hotkeys);
        let saved_cfg = self.host.app_shortcuts_config();
        let active_hotkeys = self.host.active_app_hotkeys();
        self.update(|s| {
            s.navigate_to(SettingsPage::Keybinds);
            s.clear_keybind_filters();
            s.search_query.clear();
            s.app_shortcuts = saved_cfg;
            s.active_app_hotkeys = active_hotkeys;
            s.set_keybind_filter(KeybindFilter::Changed);
        });
        self.rt.runtime_mut().frame(0.016);
        self.rt.runtime_mut().frame(0.016);
        let els = self.rt.runtime().elements();
        let has_section = els
            .iter()
            .any(|el| !el.exiting && el.key.as_deref() == Some("keybinds-section-app-shortcuts"));
        let has_jump = els
            .iter()
            .any(|el| !el.exiting && el.key.as_deref() == Some("keybinds-jump-app-shortcuts"));
        if has_section != with_active || has_jump != with_active {
            self.invariant_err = Some((
                "changed-filter-active-app-hotkeys".to_owned(),
                format!(
                    "with_active={with_active} expected section/jump={with_active}, got section={has_section} jump={has_jump}"
                ),
            ));
        }
        self.rt.mark_dirty();
    }
}
