// SPDX-License-Identifier: MIT

//! Hardware and service mutations on a single in-memory host.

use kylver_protocol::ipc::{MonitorCommand, OutputSummary, VrrMode};
use kylver_services::{AutostartEntry, AutostartSource, NewAutostartSpec, PipeWireSnapshot};

use super::KylverSettingsHost;
use crate::host::{InMemorySettingsHost, PowerLockSnapshot};

#[test]
fn in_memory_settings_host_hardware_and_service_mutations_round_trip() {
    let host = InMemorySettingsHost::new();

    check_input_round_trip(&host);
    check_displays_round_trip(&host);
    check_network_round_trip(&host);
    check_bluetooth_round_trip(&host);
    check_audio_round_trip(&host);
    check_power_round_trip(&host);
    check_autostart_round_trip(&host);

    // Launcher command history clear.
    host.clear_command_history().expect("clear history");
    assert_eq!(host.command_history_clears(), 1);
}

fn check_input_round_trip(host: &InMemorySettingsHost) {
    let input = host.load_input_config();
    assert_eq!(input.config.keyboard.layout, "us,de");
    assert!(
        input
            .available_cursor_themes
            .contains(&"Adwaita".to_owned())
    );
    assert_eq!(input.connected_devices.len(), 3);
    let mut updated_input = input.config;
    updated_input.keyboard.layout = "us,de,jp".to_owned();
    updated_input.touchpad.natural_scroll = false;
    updated_input.cursor.size = Some(32);
    host.save_input_config(&updated_input).expect("save input");
    let reloaded_input = host.load_input_config();
    assert_eq!(reloaded_input.config.keyboard.layout, "us,de,jp");
    assert!(!reloaded_input.config.touchpad.natural_scroll);
    assert_eq!(reloaded_input.config.cursor.size, Some(32));
}

fn check_displays_round_trip(host: &InMemorySettingsHost) {
    let displays = host.load_displays();
    assert_eq!(displays.outputs.len(), 2);
    let panels = &displays.outputs;
    assert_eq!(panels[0].name, "eDP-1");
    assert_eq!(panels[1].name, "DP-1");
    assert_eq!(displays.ddc_brightness.get("DP-1"), Some(&80));
    let updated_dp = host
        .apply_monitor_command(MonitorCommand::Set {
            name: "DP-1".to_owned(),
            width: None,
            height: None,
            refresh_mhz: None,
            scale_120: Some(150),
            transform: Some(1),
            x: Some(1920),
            y: Some(0),
            mirror_of: None,
            enabled: None,
            vrr: Some(VrrMode::FullscreenOnly),
            tearing: Some(kylver_protocol::ipc::TearingPolicy::Fullscreen),
            hdr: None,
            confirm: false,
            suppress_confirm_popover: false,
        })
        .expect("apply monitor set");
    assert_eq!(updated_dp.scale_120, 150);
    assert_eq!(updated_dp.transform, 1);
    assert_eq!(updated_dp.vrr, VrrMode::FullscreenOnly);
    check_tearing(&updated_dp);

    let bl = host.set_backlight_percent(55).expect("set backlight");
    assert_eq!(bl.percent, 55);
    assert_eq!(host.set_ddc_brightness("DP-1", 65).expect("set ddc"), 65);

    let mut nl = displays.night_light;
    nl.target_night_kelvin = 3400;
    nl.mode = "manual".to_owned();
    let applied_nl = host.set_night_light(&nl).expect("set night light");
    assert_eq!(applied_nl.effective_kelvin, 3400);
    assert!(applied_nl.active);

    let mut layout = host.load_displays().outputs;
    layout[1].x = 2000;
    host.save_display_layout(&layout).expect("save layout");
    assert_eq!(host.load_displays().outputs[1].x, 2000);
}

fn check_network_round_trip(host: &InMemorySettingsHost) {
    let net = host.load_network();
    assert_eq!(net.snapshot.access_points.len(), 3);
    assert_eq!(net.saved_profiles.len(), 2);
    assert_eq!(net.snapshot.vpns.len(), 1);
    host.network_scan().expect("network scan");
    assert_eq!(host.network_scans(), 1);
    host.network_connect("Studio-Guest", Some("passphrase"))
        .expect("wifi connect");
    assert_eq!(
        host.load_network().snapshot.active_ssid.as_deref(),
        Some("Studio-Guest")
    );
    host.network_set_autoconnect("wifi-kylver-0001", false)
        .expect("autoconnect");
    assert!(
        !host
            .load_network()
            .saved_profiles
            .iter()
            .find(|p| p.uuid == "wifi-kylver-0001")
            .expect("profile")
            .autoconnect
    );
    host.network_vpn_toggle("wg-work-0001", true)
        .expect("vpn connect");
    assert_eq!(
        host.load_network().snapshot.active_vpn.as_deref(),
        Some("Work WireGuard")
    );
    host.network_vpn_toggle("wg-work-0001", false)
        .expect("vpn disconnect");
    assert!(host.load_network().snapshot.active_vpn.is_none());
    host.network_forget("wifi-Studio-Guest").expect("forget");
    host.network_set_wifi(false).expect("disable wifi");
    assert!(!host.load_network().snapshot.wireless_enabled);
    host.network_disconnect(Some("enp4s0"))
        .expect("disconnect eth");
}

fn check_bluetooth_round_trip(host: &InMemorySettingsHost) {
    let bt = host.load_bluetooth();
    assert_eq!(bt.adapters.len(), 1);
    assert_eq!(bt.devices.len(), 3);
    host.bluetooth_set_discoverable(true)
        .expect("bt discoverable");
    host.bluetooth_set_discovery(true).expect("bt discovery");
    assert!(host.load_bluetooth().adapters[0].discoverable);
    assert!(host.load_bluetooth().adapters[0].discovering);
    host.bluetooth_pair("11:22:33:44:55:03").expect("bt pair");
    host.bluetooth_cancel_pairing("11:22:33:44:55:03")
        .expect("bt cancel pairing");
    assert_eq!(
        host.bluetooth_cancel_pairing_calls(),
        vec!["11:22:33:44:55:03".to_owned()]
    );
    host.bluetooth_set_trusted("11:22:33:44:55:03", true)
        .expect("bt trust");
    host.bluetooth_connect("11:22:33:44:55:03")
        .expect("bt connect");
    let dev3 = host
        .load_bluetooth()
        .devices
        .into_iter()
        .find(|d| d.address == "11:22:33:44:55:03")
        .expect("dev3");
    assert!(dev3.paired && dev3.trusted && dev3.connected);
    host.bluetooth_disconnect("11:22:33:44:55:03")
        .expect("bt disconnect");
    host.bluetooth_remove("11:22:33:44:55:03")
        .expect("bt remove");
    assert_eq!(host.load_bluetooth().devices.len(), 2);
    host.bluetooth_set_powered(false).expect("bt power off");
    assert!(!host.load_bluetooth().adapters[0].powered);
}

fn check_audio_round_trip(host: &InMemorySettingsHost) {
    let audio = host.load_audio();
    assert_eq!(audio.sinks.len(), 2);
    assert_eq!(audio.sources.len(), 2);
    check_audio_streams(&audio);
    host.audio_set_default_sink(43).expect("default sink");
    host.audio_set_default_source(53).expect("default source");
    host.audio_set_volume(43, 0.5).expect("sink volume");
    host.audio_set_muted(43, true).expect("sink mute");
    host.audio_set_stream_volume(61, 0.35)
        .expect("stream volume");
    host.audio_set_stream_muted(61, true).expect("stream mute");
    host.audio_test_sound().expect("test sound");
    assert_eq!(host.audio_test_sounds(), 1);
    let audio_after = host.load_audio();
    assert_eq!(audio_after.default_sink_id, Some(43));
    assert_eq!(audio_after.default_source_id, Some(53));
    check_volume_and_mute(&audio_after);
}

fn check_power_round_trip(host: &InMemorySettingsHost) {
    let pl = host.load_power_lock();
    assert!((pl.power.battery.percentage - 78.0).abs() < 1e-6);
    assert!((pl.power.battery.capacity - 92.0).abs() < 1e-6);
    check_charge_limit(&pl);
    host.power_set_profile("performance")
        .expect("power profile");
    host.power_set_charge_limit(true, 85).expect("charge limit");
    host.power_set_stay_awake(true).expect("stay awake");
    let pl_after = host.load_power_lock();
    assert_eq!(pl_after.power.power_profiles.active_profile, "performance");
    assert_eq!(pl_after.charge_limit_pct, 85);
    assert!(pl_after.stay_awake);
}

fn check_autostart_round_trip(host: &InMemorySettingsHost) {
    let entries = host.list_autostart();
    assert_eq!(entries.len(), 3);
    check_autostart_sources(&entries);
    let disabled_sys = host
        .set_autostart_enabled("polkit-agent", false)
        .expect("disable system entry");
    assert!(!disabled_sys.enabled);
    assert_eq!(disabled_sys.source, AutostartSource::SystemOverridden);
    let reenabled_sys = host
        .set_autostart_enabled("polkit-agent", true)
        .expect("reenable system entry");
    assert!(reenabled_sys.enabled);
    assert_eq!(reenabled_sys.source, AutostartSource::System);
    assert!(
        host.remove_autostart("polkit-agent").is_err(),
        "removing pure system autostart entry must fail"
    );
    let created = host
        .create_autostart(&NewAutostartSpec {
            name: "My Sync".to_owned(),
            exec: "my-sync --daemon".to_owned(),
            comment: "Sync daemon".to_owned(),
            icon: "folder-sync".to_owned(),
            terminal: false,
        })
        .expect("create autostart");
    assert_eq!(created.source, AutostartSource::User);
    host.remove_autostart(&created.id)
        .expect("remove user autostart");
}

fn check_tearing(updated_dp: &OutputSummary) {
    assert_eq!(
        updated_dp.tearing,
        kylver_protocol::ipc::TearingPolicy::Fullscreen
    );
}

fn check_audio_streams(audio: &PipeWireSnapshot) {
    assert_eq!(audio.playback_streams().len(), 2);
    assert_eq!(audio.record_streams().len(), 1);
    assert!(audio.mic_peak.active);
}

fn check_volume_and_mute(audio_after: &PipeWireSnapshot) {
    assert_eq!(
        audio_after
            .sinks
            .iter()
            .find(|s| s.id == 43)
            .expect("sink 43")
            .volume_pct,
        50
    );
    assert!(
        audio_after
            .streams
            .iter()
            .find(|s| s.id == 61)
            .expect("stream 61")
            .muted
    );
}

fn check_charge_limit(pl: &PowerLockSnapshot) {
    assert!(pl.charge_limit_supported);
    assert_eq!(pl.charge_limit_pct, 80);
}

fn check_autostart_sources(entries: &[AutostartEntry]) {
    assert!(entries.iter().any(|e| e.source == AutostartSource::System));
    assert!(
        entries
            .iter()
            .any(|e| e.source == AutostartSource::SystemOverridden)
    );
    assert!(entries.iter().any(|e| e.source == AutostartSource::User));
}
