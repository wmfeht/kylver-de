// SPDX-License-Identifier: MIT

use super::*;
use kylver_services::bluetooth::{BluetoothAdapter, BluetoothDevice, BluetoothSnapshot};
use kylver_services::network::{ConnectivityState, NetworkKind, NetworkSnapshot};
use kylver_services::pipewire::{
    AudioDevice, AudioStream, AudioStreamDirection, MicPeakSnapshot, PipeWireSnapshot,
};
use kylver_services::power::{PowerProfileSnapshot, PowerSnapshot};

#[test]
fn handle_settings_command_dispatches_network_bluetooth_audio_power_and_validates_args() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let hub = ServiceHub::offline();

    // Seed realistic offline snapshots for Network, Bluetooth, Audio, and Power.
    seed_wireless(&hub);
    seed_audio(&hub);
    let bat_dir = tmp.path().join("power_supply/BAT0");
    std::fs::create_dir_all(&bat_dir).expect("mkdir BAT0");
    std::fs::write(bat_dir.join("charge_control_end_threshold"), "80\n").expect("write threshold");
    hub.power().set_snapshot(PowerSnapshot {
        available: true,
        power_profiles: PowerProfileSnapshot {
            available: true,
            active_profile: "balanced".to_owned(),
            profiles: vec![
                "power-saver".to_owned(),
                "balanced".to_owned(),
                "performance".to_owned(),
            ],
        },
        ..PowerSnapshot::default()
    });
    hub.power().set_charge_limit_paths(
        tmp.path().join("power_supply"),
        Some(tmp.path().join("charge-limit.json")),
    );
    hub.sync_service_snapshots();

    let (mut host, _records) = new_test_host_with_hub(
        hub.clone(),
        DisplayCutouts::empty(),
        tmp.path().join("stay-awake"),
    );
    network_commands(&mut host);
    bluetooth_commands(&mut host, &hub);
    audio_commands(&mut host, &hub);
    invalid_volume(&mut host);
    power_commands(&mut host, &hub, &bat_dir);
    check_network_parsers(&tmp);
}

fn args(xs: &[&str]) -> Vec<String> {
    xs.iter().map(|s| (*s).to_owned()).collect()
}

fn seed_wireless(hub: &ServiceHub) {
    hub.network().set_snapshot(NetworkSnapshot {
        available: false,
        wireless_enabled: true,
        connectivity: ConnectivityState::Full,
        active_kind: NetworkKind::Wifi,
        active_iface: Some("wlan0".to_owned()),
        active_ssid: Some("Kylver-5G".to_owned()),
        signal_strength: 85,
        ..NetworkSnapshot::default()
    });
    hub.bluetooth().set_snapshot(BluetoothSnapshot {
        available: true,
        adapters: vec![BluetoothAdapter {
            path: "/org/bluez/hci0".to_owned(),
            alias: "kylver-bt".to_owned(),
            powered: true,
            discovering: false,
            discoverable: false,
        }],
        devices: vec![BluetoothDevice {
            path: "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF".to_owned(),
            address: "AA:BB:CC:DD:EE:FF".to_owned(),
            name: "Headphones".to_owned(),
            alias: "Headphones".to_owned(),
            paired: true,
            trusted: false,
            connected: false,
            ..BluetoothDevice::default()
        }],
    });
}

fn seed_audio(hub: &ServiceHub) {
    hub.pipewire().set_snapshot(PipeWireSnapshot {
        available: true,
        sinks: vec![
            AudioDevice {
                id: 42,
                name: "sink.speakers".to_owned(),
                description: "Speakers".to_owned(),
                volume: 0.7,
                volume_pct: 70,
                muted: false,
                is_default: true,
                active_port: None,
                profile: None,
                state: "running".to_owned(),
            },
            AudioDevice {
                id: 43,
                name: "sink.headphones".to_owned(),
                description: "Headphones".to_owned(),
                volume: 0.5,
                volume_pct: 50,
                muted: false,
                is_default: false,
                active_port: None,
                profile: None,
                state: "idle".to_owned(),
            },
        ],
        sources: vec![AudioDevice {
            id: 52,
            name: "source.mic".to_owned(),
            description: "Mic".to_owned(),
            volume: 0.8,
            volume_pct: 80,
            muted: false,
            is_default: true,
            active_port: None,
            profile: None,
            state: "running".to_owned(),
        }],
        streams: vec![AudioStream {
            id: 61,
            name: "firefox".to_owned(),
            description: "Firefox".to_owned(),
            app_name: Some("Firefox".to_owned()),
            app_id: None,
            media_role: None,
            sec_pid: None,
            direction: AudioStreamDirection::Playback,
            volume: 1.0,
            volume_pct: 100,
            muted: false,
            state: "running".to_owned(),
        }],
        default_sink_id: Some(42),
        default_source_id: Some(52),
        mic_peak: MicPeakSnapshot {
            active: true,
            dbfs: -25.0,
            normalized: 0.66,
            node_id: Some(70),
            recorder_app: Some("OBS".to_owned()),
        },
        ..PipeWireSnapshot::default()
    });
}

fn network_commands(host: &mut TestHost) {
    // 1. Network status + offline write commands + arg validation.
    let net_status = host
        .handle_settings_command("network-status", &[])
        .expect("network-status");
    assert_eq!(net_status["snapshot"]["active_ssid"], "Kylver-5G");
    assert!(net_status["saved_profiles"].is_array());
    assert!(net_status["dns_servers"].is_array());

    expect_rejections(
        host,
        &[
            ("network-set-wifi", &["not-a-bool"]),
            ("network-set-wifi", &["true"]),
            ("network-scan", &[]),
            ("network-connect", &[]),
            ("network-connect", &["MyWifi", "secret"]),
            ("network-disconnect", &["wlan0"]),
            ("network-connect-device", &[]),
            ("network-connect-device", &["--bad"]),
            ("network-connect-device", &["eth0"]),
            ("network-forget", &[]),
            ("network-forget", &["-bad"]),
            ("network-forget", &["bad uuid"]),
            ("network-forget", &["uuid-1"]),
            ("network-set-autoconnect", &["-bad", "true"]),
            ("network-set-autoconnect", &["uuid-1", "maybe"]),
            ("network-set-autoconnect", &["uuid-1", "true"]),
            ("network-vpn-toggle", &["wg-1", "nope"]),
            ("network-vpn-toggle", &["wg-1", "true"]),
        ],
    );

    let bad_uuid_err = host
        .handle_settings_command("network-connect", &args(&["Kylver-5G", "", "--bad"]))
        .expect_err("invalid saved profile uuid must reject");
    assert!(
        bad_uuid_err.contains("invalid connection UUID"),
        "unexpected error: {bad_uuid_err}"
    );
    let offline_saved_err = host
        .handle_settings_command(
            "network-connect",
            &args(&["Kylver-5G", "", "wifi-kylver-0001"]),
        )
        .expect_err("offline saved profile connect must fail cleanly");
    assert!(
        offline_saved_err.contains("no Wi-Fi device available"),
        "unexpected error: {offline_saved_err}"
    );
    let bad_forget_uuid_err = host
        .handle_settings_command("network-forget", &args(&["bad uuid"]))
        .expect_err("invalid forget uuid must reject");
    assert!(
        bad_forget_uuid_err.contains("invalid connection UUID"),
        "unexpected error: {bad_forget_uuid_err}"
    );
}

fn bluetooth_commands(host: &mut TestHost, hub: &ServiceHub) {
    // 2. Bluetooth status + discoverable optimistic mutation + validation.
    let bt_status = host
        .handle_settings_command("bluetooth-status", &[])
        .expect("bluetooth-status");
    assert_eq!(bt_status["adapters"][0]["discoverable"], false);

    let bt_disc = host
        .handle_settings_command("bluetooth-set-discoverable", &args(&["true"]))
        .expect("bluetooth-set-discoverable offline optimistic");
    assert_eq!(
        bt_disc,
        serde_json::json!({ "ok": true, "discoverable": true })
    );
    assert!(
        hub.bluetooth()
            .snapshot()
            .default_adapter()
            .expect("adapter")
            .discoverable
    );

    expect_rejections(
        host,
        &[
            ("bluetooth-set-powered", &["bad"]),
            ("bluetooth-set-powered", &["false"]),
            ("bluetooth-set-discovery", &["true"]),
            ("bluetooth-connect", &["invalid-mac"]),
            ("bluetooth-connect", &["AA:BB:CC:DD:EE:FF"]),
            ("bluetooth-disconnect", &["AA:BB:CC:DD:EE:FF"]),
            ("bluetooth-pair", &["AA:BB:CC:DD:EE:FF"]),
            ("bluetooth-cancel-pairing", &["invalid-mac"]),
            ("bluetooth-cancel-pairing", &["AA:BB:CC:DD:EE:FF"]),
            ("bluetooth-trust", &["AA:BB:CC:DD:EE:FF", "notbool"]),
            ("bluetooth-trust", &["AA:BB:CC:DD:EE:FF", "true"]),
            ("bluetooth-remove", &["AA:BB:CC:DD:EE:FF"]),
        ],
    );
}

fn audio_commands(host: &mut TestHost, hub: &ServiceHub) {
    // 3. Audio status + offline optimistic mutations + arg validation.
    let audio_status = host
        .handle_settings_command("audio-status", &[])
        .expect("audio-status");
    assert_eq!(audio_status["default_sink_id"], 42);
    assert_eq!(audio_status["mic_peak"]["active"], true);

    host.handle_settings_command("audio-set-default-sink", &args(&["43"]))
        .expect("set default sink");
    assert_eq!(hub.pipewire().snapshot().default_sink_id, Some(43));

    host.handle_settings_command("audio-set-default-source", &args(&["52"]))
        .expect("set default source");
    assert_eq!(hub.pipewire().snapshot().default_source_id, Some(52));

    host.handle_settings_command("audio-set-volume", &args(&["43", "0.85"]))
        .expect("set volume");
    assert_eq!(
        hub.pipewire()
            .snapshot()
            .sinks
            .iter()
            .find(|s| s.id == 43)
            .expect("sink 43")
            .volume_pct,
        85
    );

    host.handle_settings_command("audio-set-muted", &args(&["43", "true"]))
        .expect("set muted");
    assert!(
        hub.pipewire()
            .snapshot()
            .sinks
            .iter()
            .find(|s| s.id == 43)
            .expect("sink 43")
            .muted
    );

    host.handle_settings_command("audio-set-stream-volume", &args(&["61", "0.4"]))
        .expect("set stream volume");
    host.handle_settings_command("audio-set-stream-muted", &args(&["61", "true"]))
        .expect("set stream muted");
    let stream61 = hub
        .pipewire()
        .snapshot()
        .streams
        .into_iter()
        .find(|s| s.id == 61)
        .expect("stream 61");
    assert_eq!(stream61.volume_pct, 40);
    assert!(stream61.muted);

    let test_snd = host
        .handle_settings_command("audio-test-sound", &[])
        .expect("audio-test-sound offline");
    assert_eq!(
        test_snd,
        serde_json::json!({ "ok": true, "played": false, "reason": "offline" })
    );
}

fn invalid_volume(host: &mut TestHost) {
    // Reject NaN / Inf / negative / >1.5 audio volumes and non-numeric IDs.
    for bad in ["NaN", "inf", "-0.1", "1.6", "abc"] {
        assert!(
            host.handle_settings_command("audio-set-volume", &args(&["42", bad]))
                .is_err(),
            "volume `{bad}` must be rejected"
        );
    }
    assert!(
        host.handle_settings_command("audio-set-default-sink", &args(&["not-u32"]))
            .is_err()
    );
}

fn power_commands(host: &mut TestHost, hub: &ServiceHub, bat_dir: &Path) {
    // 4. Power & Idle status, profile, charge limit, stay-awake + validation.
    let pstat = host
        .handle_settings_command("power-status", &[])
        .expect("power-status");

    check_charge_status(&pstat);
    assert_eq!(pstat["stay_awake"], false);
    assert!(pstat["idle_monitor"].is_object());

    host.handle_settings_command("power-set-profile", &args(&["performance"]))
        .expect("power-set-profile");
    assert_eq!(
        hub.power().snapshot().power_profiles.active_profile,
        "performance"
    );
    assert!(
        host.handle_settings_command("power-set-profile", &args(&["unknown-profile"]))
            .is_err()
    );

    let cl_resp = host
        .handle_settings_command("power-set-charge-limit", &args(&["true", "85"]))
        .expect("power-set-charge-limit");
    assert_eq!(cl_resp["charge_limit"]["percent"], 85);
    assert_eq!(
        std::fs::read_to_string(bat_dir.join("charge_control_end_threshold"))
            .expect("read threshold")
            .trim(),
        "85"
    );

    expect_rejections(
        host,
        &[
            ("power-set-charge-limit", &["true", "30"]),
            ("power-set-charge-limit", &["true", "99"]),
        ],
    );

    let stay = host
        .handle_settings_command("power-set-stay-awake", &args(&["true"]))
        .expect("power-set-stay-awake");
    assert_eq!(stay, serde_json::json!({ "ok": true, "stay_awake": true }));
    assert!(hub.idle().snapshot().stay_awake);
}

fn check_network_parsers(tmp: &tempfile::TempDir) {
    // 5. Helper parsers for nmcli saved profiles, resolv.conf DNS, and sysfs MAC.
    let parsed = parse_nmcli_saved_profiles(
        "uuid-1:Home\\:5G:802-11-wireless:yes\nuuid-2:lo:loopback:yes\nuuid-3:Work VPN:wireguard:no\n",
    );
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0]["name"], "Home:5G");

    check_profile_flags(&parsed);
    let resolv = tmp.path().join("resolv.conf");
    std::fs::write(
        &resolv,
        "# comment\nnameserver 1.1.1.1\nnameserver 9.9.9.9\nnameserver 1.1.1.1\n",
    )
    .expect("write resolv.conf");
    assert_eq!(
        read_resolv_conf_dns(&resolv),
        vec!["1.1.1.1".to_owned(), "9.9.9.9".to_owned()]
    );

    let net_iface = tmp.path().join("sys_net/wlan0");
    std::fs::create_dir_all(&net_iface).expect("mkdir sys_net");
    std::fs::write(net_iface.join("address"), "dc:a6:32:10:22:33\n").expect("write mac");
    assert_eq!(
        read_iface_mac_address(&tmp.path().join("sys_net"), "wlan0").as_deref(),
        Some("DC:A6:32:10:22:33")
    );
    assert_eq!(
        read_iface_mac_address(&tmp.path().join("sys_net"), "../etc"),
        None
    );
}

fn expect_rejections(host: &mut TestHost, cases: &[(&str, &[&str])]) {
    for (action, values) in cases {
        assert!(
            host.handle_settings_command(action, &args(values)).is_err(),
            "expected {action} to fail with {values:?}"
        );
    }
}

fn check_charge_status(pstat: &serde_json::Value) {
    assert_eq!(pstat["charge_limit_supported"], true);
    assert_eq!(pstat["charge_limit_pct"], 80);
}

fn check_profile_flags(parsed: &[serde_json::Value]) {
    assert_eq!(parsed[0]["autoconnect"], true);
    assert_eq!(parsed[1]["kind"], "wireguard");
    assert_eq!(parsed[1]["autoconnect"], false);
}

#[test]
fn bluetooth_settings_mutations_offload_to_deferred_reply_on_live_calloop_host() {
    use calloop::EventLoop;
    use calloop::channel::{self, Channel, Event as ChannelEvent, Sender};
    use std::time::{Duration, Instant};

    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
    runtime.hub.bluetooth().set_snapshot(BluetoothSnapshot {
        available: true,
        adapters: vec![BluetoothAdapter {
            path: "/org/bluez/hci0".to_owned(),
            alias: "kylver-bt".to_owned(),
            powered: true,
            discovering: false,
            discoverable: false,
        }],
        devices: Vec::new(),
    });
    let (reply_tx, reply_rx): (Sender<DeferredShellReply>, Channel<DeferredShellReply>) =
        channel::channel();
    runtime.sync_reply_tx = Some(reply_tx);

    let mut event_loop: EventLoop<'_, HostRuntime<MockHostTransport>> =
        EventLoop::try_new().expect("create calloop EventLoop");
    event_loop
        .handle()
        .insert_source(
            reply_rx,
            |event, _, rt: &mut HostRuntime<MockHostTransport>| {
                if let ChannelEvent::Msg(reply) = event {
                    rt.wayland.shell_reply(reply.seq, reply.ok, &reply.payload);
                }
            },
        )
        .expect("insert reply source");

    // Valid mutation is offloaded asynchronously without blocking the calloop turn.
    runtime.wayland.push_event(WaylandEvent::ShellCommand {
        seq: 41,
        target: "settings".to_owned(),
        action: "bluetooth-set-discoverable".to_owned(),
        args_json: r#"["true"]"#.to_owned(),
    });
    runtime.process_wayland_events();
    assert!(
        records
            .lock()
            .expect("records lock")
            .shell_replies
            .is_empty(),
        "deferred bluetooth mutation must not emit synchronous inline reply"
    );

    let deadline = Instant::now() + Duration::from_secs(2);
    while records
        .lock()
        .expect("records lock")
        .shell_replies
        .is_empty()
    {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for deferred reply"
        );
        event_loop
            .dispatch(Some(Duration::from_millis(10)), &mut runtime)
            .expect("dispatch calloop");
    }

    let replies = records.lock().expect("records lock").shell_replies.clone();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].0, 41);
    assert!(replies[0].1);
    let body: serde_json::Value = serde_json::from_str(&replies[0].2).expect("json");
    assert_eq!(
        body,
        serde_json::json!({ "ok": true, "discoverable": true })
    );

    // Invalid MAC rejects synchronously without spawning background work.
    runtime.wayland.push_event(WaylandEvent::ShellCommand {
        seq: 42,
        target: "settings".to_owned(),
        action: "bluetooth-connect".to_owned(),
        args_json: r#"["not-a-mac"]"#.to_owned(),
    });
    runtime.process_wayland_events();
    let replies = records.lock().expect("records lock").shell_replies.clone();
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[1].0, 42);
    assert!(!replies[1].1);
}

#[test]
fn audio_edits_bind_to_existing_nodes_and_preserve_unrelated_state() {
    let tmp = tempfile::tempdir().expect("private state");
    let hub = ServiceHub::offline();
    seed_audio(&hub);
    let (mut host, _) = new_test_host_with_hub(
        hub.clone(),
        DisplayCutouts::empty(),
        tmp.path().join("stay-awake"),
    );
    let before = hub.pipewire().snapshot();
    expect_rejections(
        &mut host,
        &[
            ("audio-set-default-sink", &["52"]),
            ("audio-set-default-source", &["42"]),
            ("audio-set-stream-muted", &["42", "true"]),
            ("audio-set-muted", &["61", "true"]),
            ("audio-set-stream-volume", &["999", "1"]),
            ("audio-set-volume", &["999", "1"]),
            ("audio-set-muted", &["43", "true", "require_default"]),
            ("audio-set-muted", &["42", "true", "typo"]),
            ("audio-set-muted", &["42"]),
        ],
    );
    assert_eq!(hub.pipewire().snapshot(), before);
    for status in ["applied", "unchanged"] {
        let response = host
            .handle_settings_command("audio-set-muted", &args(&["42", "true", "require_default"]))
            .expect("desired mute");
        assert_eq!(response["status"], status);
    }
    let mut expected = before;
    expected.sinks[0].muted = true;
    assert_eq!(hub.pipewire().snapshot(), expected);
}

fn seed_routable_audio_snapshot(hub: &ServiceHub) -> kylver_services::PipeWireSnapshot {
    use kylver_services::{
        AudioDeviceIdentity, AudioRoutingCapabilities, AudioRoutingSnapshot, AudioStreamRouting,
        ObservedRoute,
    };

    seed_audio(hub);
    let mut snap = hub.pipewire().snapshot();
    snap.routing = AudioRoutingSnapshot {
        generation: 1,
        capabilities: AudioRoutingCapabilities {
            stream_routing: true,
            targeted_test_sound: true,
            remember_routes: true,
            wireplumber_active: true,
            unavailable_reason: None,
        },
        has_link_topology: true,
        links: Vec::new(),
        device_meta: [
            (
                42,
                AudioDeviceIdentity {
                    object_serial: Some(420),
                    device_key: "alsa_output.speakers".to_owned(),
                    port_key: Some("Speakers".to_owned()),
                    can_test_sound: true,
                },
            ),
            (
                43,
                AudioDeviceIdentity {
                    object_serial: Some(430),
                    device_key: "bluez_output.sony".to_owned(),
                    port_key: Some("Headphones".to_owned()),
                    can_test_sound: true,
                },
            ),
        ]
        .into_iter()
        .collect(),
        stream_meta: [(
            61,
            AudioStreamRouting {
                object_serial: Some(610),
                app_id: Some("org.mozilla.firefox".to_owned()),
                media_role: Some("Video".to_owned()),
                stream_discriminator: Some("Video".to_owned()),
                explicit_target: false,
                immovable_reason: None,
                observed_route: ObservedRoute::Direct {
                    device_id: 42,
                    device_serial: Some(420),
                },
            },
        )]
        .into_iter()
        .collect(),
        saved_routes: Vec::new(),
    };
    hub.pipewire().set_snapshot(snap.clone());
    snap
}

#[test]
fn audio_routing_commands_move_remember_and_forget_with_validation() {
    use kylver_services::{
        AudioMoveOutcome, AudioMoveRequest, AudioMoveStatus, AudioStreamDirection, ObservedRoute,
        RememberRouteRequest, RememberRouteUpdate, SavedAudioDeviceTarget, SavedAudioRouteKey,
    };

    let tmp = tempfile::tempdir().expect("private state");
    let hub = ServiceHub::offline();
    hub.pipewire()
        .set_route_store_path(tmp.path().join("audio-routes.toml"));
    let snap = seed_routable_audio_snapshot(&hub);

    let (mut host, _) = new_test_host_with_hub(
        hub.clone(),
        DisplayCutouts::empty(),
        tmp.path().join("stay-awake"),
    );

    let req = AudioMoveRequest {
        request_id: "shell-move-1".to_owned(),
        direction: AudioStreamDirection::Playback,
        stream: snap.stream_handle(61).expect("stream handle"),
        expected_device: snap.device_handle(42),
        target_device: snap.device_handle(43).expect("target handle"),
    };
    let req_json = serde_json::to_string(&req).expect("serialize move req");
    let raw_outcome = host
        .handle_settings_command("audio-move-stream", &args(&[&req_json]))
        .expect("audio-move-stream");
    let outcome: AudioMoveOutcome = serde_json::from_value(raw_outcome).expect("outcome");
    assert_eq!(outcome.status, AudioMoveStatus::Accepted);
    assert_eq!(
        outcome.observed_route,
        ObservedRoute::Direct {
            device_id: 43,
            device_serial: Some(430),
        }
    );
    assert_eq!(hub.pipewire().snapshot().default_sink_id, Some(42));

    let remember_req = RememberRouteRequest {
        updates: vec![RememberRouteUpdate {
            key: SavedAudioRouteKey {
                app_id: "org.mozilla.firefox".to_owned(),
                direction: AudioStreamDirection::Playback,
                role_discriminator: "Video".to_owned(),
            },
            target: Some(SavedAudioDeviceTarget {
                device_key: "bluez_output.sony".to_owned(),
                port: Some("Headphones".to_owned()),
                last_known_label: "Sony WH-1000XM5".to_owned(),
            }),
        }],
    };
    let rem_json = serde_json::to_string(&remember_req).expect("serialize remember");
    let rem_resp = host
        .handle_settings_command("audio-set-remember-route", &args(&[&rem_json]))
        .expect("remember route");
    assert_eq!(rem_resp["ok"], true);
    assert_eq!(hub.pipewire().saved_routes().len(), 1);

    let forget_resp = host
        .handle_settings_command("audio-forget-device-routes", &args(&["bluez_output.sony"]))
        .expect("forget device routes");
    assert_eq!(forget_resp["ok"], true);
    assert!(hub.pipewire().saved_routes().is_empty());

    let bad_target = host
        .handle_settings_command("audio-test-sound", &args(&["999"]))
        .expect("unknown target json");
    assert_eq!(bad_target["played"], false);
    assert_eq!(bad_target["reason"], "playback_failed");
}

#[test]
fn audio_set_mic_monitor_validates_args() {
    let tmp = tempfile::tempdir().expect("private state");
    let hub = ServiceHub::offline();
    let (mut host, _) =
        new_test_host_with_hub(hub, DisplayCutouts::empty(), tmp.path().join("stay-awake"));

    let start_resp = host
        .handle_settings_command("audio-set-mic-monitor", &args(&["true", "52"]))
        .expect("mic monitor start");
    assert_eq!(start_resp["ok"], true);
    assert_eq!(start_resp["active"], true);
    assert_eq!(start_resp["source_id"], 52);

    let stop_resp = host
        .handle_settings_command("audio-set-mic-monitor", &args(&["false"]))
        .expect("mic monitor stop");
    assert_eq!(stop_resp["ok"], true);
    assert_eq!(stop_resp["active"], false);

    assert!(
        host.handle_settings_command("audio-set-mic-monitor", &[])
            .is_err()
    );
    assert!(
        host.handle_settings_command("audio-set-mic-monitor", &args(&["maybe"]))
            .is_err()
    );
    assert!(
        host.handle_settings_command("audio-set-mic-monitor", &args(&["true", "not-u32"]))
            .is_err()
    );
}
