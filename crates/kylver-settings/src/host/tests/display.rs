// SPDX-License-Identifier: MIT

//! Display ordering and night-light schedules.

use kylver_protocol::ipc::{MonitorCommand, NightLightCommand, OutputSummary, VrrMode};
use kylver_services::ServicePaths;
use std::fs;
use std::path::Path;

use super::KylverSettingsHost;
use crate::host::{
    InMemorySettingsHost, LiveSettingsHost, NightLightSettings, build_night_light_commands,
    order_display_layout_commands,
};

#[test]
fn build_night_light_commands_separates_schedule_and_solar_and_clamps_transition() {
    let base = NightLightSettings {
        enabled: true,
        active: true,
        effective_kelvin: 3800,
        target_night_kelvin: 3800,
        mode: "manual".to_owned(),
        start_minute: 1320,
        end_minute: 420,
        latitude_deg: Some(48.1351),
        longitude_deg: Some(11.5820),
        transition_mins: 900,
        ..NightLightSettings::default()
    };

    // Manual mode: omits both schedule and solar args, clamps transition_mins to 720, no On.
    let manual = build_night_light_commands(&base);
    assert_eq!(manual.len(), 1);
    assert_eq!(
        manual[0],
        NightLightCommand::Set {
            temperature_k: Some(3800),
            mode: Some("manual".to_owned()),
            start_minute: None,
            end_minute: None,
            latitude_deg: None,
            longitude_deg: None,
            transition_mins: Some(720),
        }
    );

    check_scheduled_and_solar_modes(&base);
    // Off mode: single Set { mode: Some("off") } with no redundant trailing Off.
    let off = build_night_light_commands(&NightLightSettings {
        enabled: false,
        mode: "off".to_owned(),
        transition_mins: 30,
        ..base.clone()
    });
    assert_eq!(off.len(), 1);
    assert_eq!(
        off[0],
        NightLightCommand::Set {
            temperature_k: Some(3800),
            mode: Some("off".to_owned()),
            start_minute: None,
            end_minute: None,
            latitude_deg: None,
            longitude_deg: None,
            transition_mins: Some(30),
        }
    );

    // Disabled while preserving a schedule mode: Set followed by a single Off.
    let disabled_sched = build_night_light_commands(&NightLightSettings {
        enabled: false,
        mode: "schedule".to_owned(),
        transition_mins: 30,
        ..base
    });
    assert_eq!(disabled_sched.len(), 2);
    assert_eq!(disabled_sched[1], NightLightCommand::Off);
}

fn check_scheduled_and_solar_modes(base: &NightLightSettings) {
    // Schedule mode: populates start/end only (strips lat/lon even when populated), no On.
    let sched = build_night_light_commands(&NightLightSettings {
        mode: "schedule".to_owned(),
        transition_mins: 45,
        ..base.clone()
    });
    assert_eq!(sched.len(), 1);
    assert_eq!(
        sched[0],
        NightLightCommand::Set {
            temperature_k: Some(3800),
            mode: Some("schedule".to_owned()),
            start_minute: Some(1320),
            end_minute: Some(420),
            latitude_deg: None,
            longitude_deg: None,
            transition_mins: Some(45),
        }
    );

    // Auto-solar & solar modes: populates lat/lon only (strips start/end), no On.
    for solar_mode in ["auto-solar", "solar"] {
        let solar = build_night_light_commands(&NightLightSettings {
            mode: solar_mode.to_owned(),
            transition_mins: 30,
            ..base.clone()
        });
        assert_eq!(solar.len(), 1);
        assert_eq!(
            solar[0],
            NightLightCommand::Set {
                temperature_k: Some(3800),
                mode: Some(solar_mode.to_owned()),
                start_minute: None,
                end_minute: None,
                latitude_deg: Some(48.1351),
                longitude_deg: Some(11.5820),
                transition_mins: Some(30),
            }
        );
    }
}
fn make_out(name: &str, enabled: bool, mirror_of: Option<&str>) -> OutputSummary {
    OutputSummary {
        name: name.to_owned(),
        make: "Test".to_owned(),
        model: "Panel".to_owned(),
        serial: "SN-001".to_owned(),
        description: "Test Panel".to_owned(),
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        transform: 0,
        physical_width_mm: 527,
        physical_height_mm: 296,
        internal: false,
        enabled,
        focused: false,
        mirror_of: mirror_of.map(str::to_owned),
        available_modes: Vec::new(),
        active_workspace: 1,
        gamma_controlled: false,
        vrr: VrrMode::Off,
        vrr_capable: false,
        vrr_active: false,
        tearing: kylver_protocol::ipc::TearingPolicy::Off,
        async_flip_capable: false,
        ..OutputSummary::default()
    }
}
#[test]
fn order_display_layout_commands_orders_safely_and_rejects_invalid_layouts() {
    // Swapping the active output: DP-1 (enabled independent) must be sent before eDP-1 (disabled),
    // and per-output tearing policy must be forwarded in MonitorCommand::Set.
    let mut dp1 = make_out("DP-1", true, None);
    dp1.tearing = kylver_protocol::ipc::TearingPolicy::Fullscreen;
    let swapped = order_display_layout_commands(&[make_out("eDP-1", false, None), dp1])
        .expect("valid active swap");
    let names: Vec<&str> = swapped
        .iter()
        .filter_map(|cmd| match cmd {
            MonitorCommand::Set { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(names, vec!["DP-1", "eDP-1"]);
    assert!(matches!(
        &swapped[0],
        MonitorCommand::Set {
            tearing: Some(kylver_protocol::ipc::TearingPolicy::Fullscreen),
            ..
        }
    ));
    assert!(matches!(
        &swapped[1],
        MonitorCommand::Set {
            tearing: Some(kylver_protocol::ipc::TearingPolicy::Off),
            ..
        }
    ));

    // Swapping mirror roles + disabling third display:
    // independent -> mirrored -> disabled.
    let mirrored_swap = order_display_layout_commands(&[
        make_out("HDMI-A-1", false, None),
        make_out("eDP-1", true, Some("DP-1")),
        make_out("DP-1", true, None),
    ])
    .expect("valid mirror swap");
    let mirror_names: Vec<&str> = mirrored_swap
        .iter()
        .filter_map(|cmd| match cmd {
            MonitorCommand::Set { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(mirror_names, vec!["DP-1", "eDP-1", "HDMI-A-1"]);

    check_invalid_layouts();
}
fn check_invalid_layouts() {
    // Reject empty, all-disabled, and all-mirrored layouts up front.
    assert!(order_display_layout_commands(&[]).is_err());
    assert!(
        order_display_layout_commands(&[
            make_out("eDP-1", false, None),
            make_out("DP-1", false, None),
        ])
        .is_err()
    );
    assert!(
        order_display_layout_commands(&[
            make_out("eDP-1", true, Some("DP-1")),
            make_out("DP-1", true, Some("eDP-1")),
        ])
        .is_err()
    );
}

#[test]
fn in_memory_set_stay_awake_and_integer_solar_toml_coordinates_stay_consistent() {
    let mem = InMemorySettingsHost::new();
    mem.set_stay_awake(true).expect("set_stay_awake");
    let power = mem.load_power_lock();
    assert!(power.stay_awake);
    assert!(power.idle_monitor.as_ref().is_some_and(|m| m.stay_awake));

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let paths = ServicePaths::in_dir(tmp.path());
    let nl_path = paths
        .shell_config
        .as_deref()
        .and_then(Path::parent)
        .expect("config dir")
        .join("night_light.toml");
    fs::create_dir_all(nl_path.parent().expect("parent")).expect("mkdir");
    fs::write(
            &nl_path,
            "enabled = true\nnight_temp_k = 4100\ntransition_mins = 999\n[mode]\nkind = \"auto-solar\"\nlatitude_deg = 52\nlongitude_deg = 13\n",
        )
        .expect("write night_light.toml");

    let live = LiveSettingsHost::with_service_paths(
        paths,
        Some(tmp.path().join("config/keybinds.toml")),
        tmp.path().join("missing.sock"),
        None,
    );
    let displays = live.load_displays();
    assert_eq!(displays.night_light.mode, "auto-solar");
    assert_eq!(displays.night_light.latitude_deg, Some(52.0));
    assert_eq!(displays.night_light.longitude_deg, Some(13.0));

    let transition = displays.night_light.transition_mins;
    assert_eq!(transition, 720);
}

#[test]
fn apply_display_layout_with_rollback_replays_baseline_and_reports_rollback_errors() {
    let mut base_edp = make_out("eDP-1", true, None);
    base_edp.transform = 0;
    let mut base_dp = make_out("DP-1", true, None);
    base_dp.transform = 0;
    let baseline = vec![base_edp.clone(), base_dp.clone()];

    let mut next_edp = base_edp;
    next_edp.transform = 1;
    let mut next_dp = base_dp;
    next_dp.transform = 3;
    let staged = vec![next_edp, next_dp];

    let mut seen = Vec::new();
    let err = crate::host::apply_display_layout_with_rollback(&staged, &baseline, |cmd| {
        let MonitorCommand::Set {
            name, transform, ..
        } = cmd
        else {
            panic!("expected Set command");
        };
        seen.push((name.clone(), transform));
        if name == "DP-1" && transform == Some(3) {
            return Err("dp modeset failed".to_owned());
        }
        Ok(make_out(&name, true, None))
    })
    .expect_err("layout apply must fail");

    assert_eq!(err, "dp modeset failed");
    assert_eq!(
        seen,
        vec![
            ("eDP-1".to_owned(), Some(1)),
            ("DP-1".to_owned(), Some(3)),
            ("eDP-1".to_owned(), Some(0)),
        ]
    );

    let rb_err = crate::host::apply_display_layout_with_rollback(&staged, &baseline, |cmd| {
        let MonitorCommand::Set {
            name, transform, ..
        } = cmd
        else {
            panic!("expected Set command");
        };
        if name == "DP-1" {
            return Err("dp modeset failed".to_owned());
        }
        if name == "eDP-1" && transform == Some(0) {
            return Err("edp rollback stuck".to_owned());
        }
        Ok(make_out(&name, true, None))
    })
    .expect_err("layout apply with failed rollback must report both errors");

    assert!(rb_err.contains("dp modeset failed"));
    assert!(rb_err.contains("eDP-1: edp rollback stuck"));
}

#[test]
fn in_memory_apply_layout_is_atomic_on_error() {
    let mem = InMemorySettingsHost::new();
    mem.set_monitor_set_error("DP-1", Some("modeset busy".to_owned()));
    let entry = |name: &str, transform: u8| kylver_protocol::ipc::MonitorLayoutEntry {
        name: name.to_owned(),
        transform: Some(transform),
        ..kylver_protocol::ipc::MonitorLayoutEntry::default()
    };

    let err = mem
        .apply_monitor_command(MonitorCommand::ApplyLayout {
            outputs: vec![entry("eDP-1", 1), entry("DP-1", 1)],
        })
        .expect_err("batch must fail when DP-1 fails");

    assert_eq!(err, "modeset busy");
    let outputs = mem.load_displays().outputs;
    assert_eq!(outputs[0].transform, 0);
    assert_eq!(outputs[1].transform, 0);
}

#[test]
fn in_memory_apply_layout_orders_enable_before_disable() {
    let mem = InMemorySettingsHost::new();
    mem.mutate_displays(|d| {
        if let Some(dp) = d.outputs.iter_mut().find(|o| o.name == "DP-1") {
            dp.enabled = false;
        }
    });
    let entry = |name: &str, enabled: bool| kylver_protocol::ipc::MonitorLayoutEntry {
        name: name.to_owned(),
        enabled: Some(enabled),
        ..kylver_protocol::ipc::MonitorLayoutEntry::default()
    };

    mem.apply_monitor_command(MonitorCommand::ApplyLayout {
        outputs: vec![entry("eDP-1", false), entry("DP-1", true)],
    })
    .expect("ApplyLayout must sort enabled independent outputs before disabled ones");

    let outputs = mem.load_displays().outputs;
    let edp = outputs.iter().find(|o| o.name == "eDP-1").expect("eDP-1");
    let dp = outputs.iter().find(|o| o.name == "DP-1").expect("DP-1");
    assert!(!edp.enabled);
    assert!(dp.enabled);
}

fn legacy_monitor_reply(
    req: &kylver_protocol::ipc::ControlRequest,
    list_payload: &serde_json::Value,
) -> kylver_protocol::ipc::ControlResponse {
    use kylver_protocol::ipc::{ControlRequest, ControlResponse};
    match req {
        ControlRequest::Monitor {
            command: MonitorCommand::ApplyLayout { .. },
        } => ControlResponse::err("invalid control request: unknown variant `apply-layout`"),
        ControlRequest::Monitor {
            command: MonitorCommand::List,
        } => ControlResponse::Ok {
            message: Some("monitors".to_owned()),
            data: Some(list_payload.clone()),
        },
        ControlRequest::Monitor {
            command: MonitorCommand::Set { name, .. },
        } if name == "DP-1" => ControlResponse::err("dp failed"),
        ControlRequest::Monitor {
            command: MonitorCommand::Set { name, .. },
        } => ControlResponse::Ok {
            message: Some("updated".to_owned()),
            data: Some(serde_json::to_value(make_out(name, true, None)).expect("val")),
        },
        _ => ControlResponse::err("unexpected request"),
    }
}

fn spawn_legacy_monitor_server(
    listener: std::os::unix::net::UnixListener,
    requests: std::sync::Arc<std::sync::Mutex<Vec<kylver_protocol::ipc::ControlRequest>>>,
) -> std::thread::JoinHandle<()> {
    use std::io::{BufRead, BufReader, Write};
    let baseline_outputs = vec![make_out("eDP-1", true, None), make_out("DP-1", true, None)];
    let list_payload = serde_json::to_value(&baseline_outputs).expect("serialize list");
    std::thread::spawn(move || {
        for _ in 0..5 {
            let Ok((stream, _)) = listener.accept() else {
                break;
            };
            let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
            let mut line = String::new();
            if reader.read_line(&mut line).expect("read") == 0 {
                break;
            }
            let req = serde_json::from_str(line.trim()).expect("parse request");
            let resp = legacy_monitor_reply(&req, &list_payload);
            requests.lock().expect("lock").push(req);
            let mut writer = stream;
            writeln!(writer, "{}", serde_json::to_string(&resp).expect("json")).expect("write");
            writer.flush().expect("flush");
        }
    })
}

#[test]
fn live_save_display_layout_sends_apply_layout_and_falls_back_on_legacy_compositor() {
    use kylver_protocol::ipc::ControlRequest;
    use std::os::unix::net::UnixListener;
    use std::sync::{Arc, Mutex};

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let sock_path = tmp.path().join("kylver.sock");
    let listener = UnixListener::bind(&sock_path).expect("bind socket");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let handle = spawn_legacy_monitor_server(listener, Arc::clone(&requests));

    let paths = ServicePaths::in_dir(tmp.path());
    let live = LiveSettingsHost::with_service_paths(paths, None, sock_path, None);
    let mut edp = make_out("eDP-1", true, None);
    edp.transform = 1;
    let mut dp = make_out("DP-1", true, None);
    dp.transform = 1;

    let err = live
        .save_display_layout(&[edp, dp])
        .expect_err("fallback must propagate DP-1 error");
    handle.join().expect("server thread");

    assert_eq!(err, "dp failed");
    let recorded = requests.lock().expect("lock");
    assert!(matches!(
        recorded.first(),
        Some(ControlRequest::Monitor {
            command: MonitorCommand::ApplyLayout { .. }
        })
    ));
    assert!(matches!(
        recorded.last(),
        Some(ControlRequest::Monitor {
            command: MonitorCommand::Set {
                name,
                transform: Some(0),
                ..
            }
        }) if name == "eDP-1"
    ));
}
