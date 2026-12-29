// SPDX-License-Identifier: MIT

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use tempfile::TempDir;

use super::mic_monitor::{
    MIC_MONITOR_CHANNELS, MIC_MONITOR_FORMAT, MIC_MONITOR_MEDIA_ROLE, MIC_MONITOR_SAMPLE_RATE,
    MIC_MONITOR_UPDATE_INTERVAL, MicPeakDecoder, build_pw_cat_args, resolve_mic_monitor_target,
};
use super::snapshot::{
    AudioDevice, DBFS_SILENCE, MIC_MONITOR_APP_NAME, MIC_MONITOR_NODE_NAME, MicPeakSnapshot,
    PipeWireSnapshot, is_mic_monitor_stream, linear_to_dbfs, normalize_dbfs, pcm_f32le_peak,
    pcm_f32le_peak_dbfs,
};
use super::{AudioDeviceIdentity, ParsedPwDump, PipeWireService, parse_pw_dump_audio};

fn f32_bytes(samples: &[f32]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

fn source_device(id: u32, name: &str, is_default: bool) -> AudioDevice {
    AudioDevice {
        id,
        name: name.to_owned(),
        description: name.to_owned(),
        volume: 1.0,
        volume_pct: 100,
        muted: false,
        is_default,
        active_port: None,
        profile: None,
        state: "idle".to_owned(),
    }
}

fn two_source_snapshot() -> PipeWireSnapshot {
    let mut snap = PipeWireSnapshot {
        available: true,
        sources: vec![
            source_device(51, "alsa_input.mic_a", true),
            source_device(52, "alsa_input.mic_b", false),
        ],
        default_source_id: Some(51),
        ..PipeWireSnapshot::default()
    };
    snap.routing.device_meta.insert(
        51,
        AudioDeviceIdentity {
            object_serial: Some(510),
            device_key: "alsa_input.mic_a".to_owned(),
            port_key: None,
            can_test_sound: false,
        },
    );
    snap.routing.device_meta.insert(
        52,
        AudioDeviceIdentity {
            object_serial: Some(520),
            device_key: "alsa_input.mic_b".to_owned(),
            port_key: None,
            can_test_sound: false,
        },
    );
    snap
}

#[test]
fn pcm_f32le_peak_handles_silence_normal_clipping_trailing_and_non_finite() {
    assert_eq!(
        (pcm_f32le_peak(&[]), pcm_f32le_peak(&[1, 2, 3])),
        (0.0, 0.0)
    );
    assert!((pcm_f32le_peak_dbfs(&[]) - DBFS_SILENCE).abs() < 1e-6);
    assert!((pcm_f32le_peak_dbfs(&[1, 2, 3]) - DBFS_SILENCE).abs() < 1e-6);

    let silence = f32_bytes(&[0.0, -0.0, 0.0]);
    assert!((pcm_f32le_peak_dbfs(&silence) - DBFS_SILENCE).abs() < 1e-6);

    let normal = f32_bytes(&[0.1, -0.5, 0.25]);
    assert!((pcm_f32le_peak_dbfs(&normal) - linear_to_dbfs(0.5)).abs() < 1e-6);

    let clipped = f32_bytes(&[0.2, 1.8, -2.5]);
    assert!((pcm_f32le_peak_dbfs(&clipped) - 0.0).abs() < 1e-6);

    let non_finite = f32_bytes(&[f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.25]);
    assert!((pcm_f32le_peak(&non_finite) - 0.25).abs() < 1e-6);

    let only_bad = f32_bytes(&[f32::NAN, f32::INFINITY, f32::NEG_INFINITY]);
    assert_eq!(pcm_f32le_peak(&only_bad), 0.0);

    let mut with_trailing = f32_bytes(&[0.125, -0.25]);
    with_trailing.extend_from_slice(&[0xAA, 0xBB, 0xCC]);
    assert!((pcm_f32le_peak(&with_trailing) - 0.25).abs() < 1e-6);
}

#[test]
fn decoder_throttles_cadence_and_preserves_split_samples() {
    let hz = 1.0 / MIC_MONITOR_UPDATE_INTERVAL.as_secs_f64();
    assert!(
        (15.0..=30.0).contains(&hz),
        "expected 15-30 Hz cadence, got {hz} Hz"
    );

    let start = Instant::now();
    let mut decoder = MicPeakDecoder::new(Duration::from_millis(50));

    let first = f32_bytes(&[0.2]);
    let (peak, dbfs) = decoder.push(&first, start).expect("initial emit");
    assert!((peak - 0.2).abs() < 1e-6);
    assert!((dbfs - linear_to_dbfs(0.2)).abs() < 1e-6);

    // Split a 0.75 sample across two misaligned reads within the throttle window.
    let split_sample = 0.75_f32.to_le_bytes();
    assert!(
        decoder
            .push(&split_sample[..2], start + Duration::from_millis(10))
            .is_none()
    );
    let mut rest = split_sample[2..].to_vec();
    rest.extend_from_slice(&f32_bytes(&[0.1]));
    assert!(
        decoder
            .push(&rest, start + Duration::from_millis(25))
            .is_none()
    );

    let silence = f32_bytes(&[0.0, 0.0]);
    let (window_peak, window_dbfs) = decoder
        .push(&silence, start + Duration::from_millis(50))
        .expect("emit after interval");
    assert!((window_peak - 0.75).abs() < 1e-6);
    assert!((window_dbfs - linear_to_dbfs(0.75)).abs() < 1e-6);

    let (decayed_peak, decayed_dbfs) = decoder
        .push(&silence, start + Duration::from_millis(100))
        .expect("decay emit");
    assert_eq!(decayed_peak, 0.0);
    assert!((decayed_dbfs - DBFS_SILENCE).abs() < 1e-6);
}

#[test]
fn pw_cat_args_use_low_rate_mono_f32_and_tagged_properties() {
    assert_eq!(
        (
            MIC_MONITOR_SAMPLE_RATE,
            MIC_MONITOR_CHANNELS,
            MIC_MONITOR_FORMAT,
            MIC_MONITOR_MEDIA_ROLE,
        ),
        (16_000, 1, "f32", "Monitoring")
    );

    let args = build_pw_cat_args(Some("510"));
    let expected = [
        "--record",
        "--raw",
        "--rate=16000",
        "--channels=1",
        "--format=f32",
        "--media-role=Monitoring",
        "--target=510",
    ];
    assert!(expected.iter().all(|flag| args.iter().any(|a| a == flag)));
    assert_eq!(args.last().map(String::as_str), Some("-"));

    let props_idx = args
        .iter()
        .position(|a| a == "--properties")
        .expect("--properties flag");
    let props = &args[props_idx + 1];
    assert!(
        props.contains(MIC_MONITOR_NODE_NAME)
            && props.contains(MIC_MONITOR_APP_NAME)
            && props.contains("node.dont-reconnect = true")
    );

    let snap = two_source_snapshot();
    assert_eq!(
        (
            resolve_mic_monitor_target(&snap, Some(52)),
            resolve_mic_monitor_target(&snap, Some(999)),
            resolve_mic_monitor_target(&snap, None),
        ),
        (
            Some((52, "520".to_owned())),
            Some((51, "510".to_owned())),
            Some((51, "510".to_owned())),
        )
    );
}

#[test]
fn routing_dump_filters_tagged_mic_monitor_and_keeps_discord() {
    assert!(is_mic_monitor_stream(MIC_MONITOR_NODE_NAME, None));
    assert!(is_mic_monitor_stream(
        "pw-cat-123",
        Some(MIC_MONITOR_APP_NAME)
    ));
    assert!(!is_mic_monitor_stream("discord-capture", Some("Discord")));

    let dump = serde_json::json!([
        {"id":1,"type":"PipeWire:Interface:Client","info":{"props":{"application.name":"WirePlumber"}}},
        {"id":2,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},"metadata":[
            {"subject":0,"key":"default.audio.source","value":{"name":"source_mic"}}
        ]},
        {"id":53,"type":"PipeWire:Interface:Link","info":{"output-node-id":20,"input-node-id":32,"state":"active"}},
        {"id":20,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"node.name":"source_mic","node.description":"USB Mic","media.class":"Audio/Source","object.serial":200}}},
        {"id":31,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"node.name":"discord-capture","media.class":"Stream/Input/Audio","application.name":"Discord","object.serial":301}}},
        {"id":32,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"node.name":MIC_MONITOR_NODE_NAME,"media.class":"Stream/Input/Audio","application.name":"pw-cat","object.serial":302}}},
        {"id":33,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"node.name":"pw-cat-monitor","media.class":"Stream/Input/Audio","application.name":MIC_MONITOR_APP_NAME,"object.serial":303}}},
        {"id":52,"type":"PipeWire:Interface:Link","info":{"output-node-id":20,"input-node-id":31,"state":"active"}},
        {"id":54,"type":"PipeWire:Interface:Link","info":{"output-node-id":20,"input-node-id":33,"state":"active"}}
    ]);

    let parsed = parse_pw_dump_audio(&dump.to_string()).expect("parse dump");
    assert_eq!(parsed.streams.len(), 1);
    assert_eq!(
        (parsed.streams[0].id, parsed.streams[0].app_name.as_deref()),
        (31, Some("Discord"))
    );
    let excluded = parsed.nodes.iter().all(|n| n.id != 32 && n.id != 33)
        && !parsed.routing.stream_meta.contains_key(&32)
        && !parsed.routing.stream_meta.contains_key(&33)
        && parsed.nodes.iter().all(|n| !n.is_recording_mic)
        && parsed.routing.links.len() == 1
        && parsed.routing.links[0].input_node_id == 31;
    assert!(excluded);
}

fn write_fake_pw_cat(dir: &Path, log_path: &Path, pid_path: &Path) -> String {
    let script = dir.join("fake-pw-cat");
    let body = format!(
        r#"#!/usr/bin/python3
import os, struct, sys, time
args = sys.argv[1:]
with open({log_path:?}, "a", encoding="utf-8") as f:
    f.write(" ".join(args) + "\n")
with open({pid_path:?}, "w", encoding="utf-8") as f:
    f.write(str(os.getpid()))
target = next((a.split("=", 1)[1] for a in args if a.startswith("--target=")), "")
amp = 0.25 if target == "510" else 0.5
frame = struct.pack("<f", amp) * 256
while True:
    sys.stdout.buffer.write(frame)
    sys.stdout.buffer.flush()
    time.sleep(0.02)
"#,
        log_path = log_path.to_string_lossy(),
        pid_path = pid_path.to_string_lossy(),
    );
    std::fs::write(&script, body).expect("write fake pw-cat");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
        .expect("chmod fake pw-cat");
    script.to_string_lossy().into_owned()
}

fn pid_alive(pid: i32) -> bool {
    let proc_stat = Path::new("/proc").join(pid.to_string()).join("stat");
    let Ok(contents) = std::fs::read_to_string(proc_stat) else {
        return false;
    };
    !contents
        .rsplit_once(") ")
        .is_some_and(|(_, rest)| rest.starts_with('Z'))
}

fn peak_matches(peak: &MicPeakSnapshot, node_id: u32, expected_dbfs: f64) -> bool {
    peak.active && peak.node_id == Some(node_id) && (peak.dbfs - expected_dbfs).abs() < 0.2
}

fn wait_for_peak(
    svc: &PipeWireService,
    node_id: u32,
    expected_dbfs: f64,
    log_path: &Path,
) -> MicPeakSnapshot {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let peak = svc.snapshot().mic_peak;
        if peak_matches(&peak, node_id, expected_dbfs) {
            return peak;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for source {node_id} peak: {peak:?}, log={:?}, active={}",
            std::fs::read_to_string(log_path),
            svc.is_mic_monitor_active()
        );
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn read_pid(pid_path: &Path) -> i32 {
    std::fs::read_to_string(pid_path)
        .expect("read pid")
        .trim()
        .parse()
        .expect("parse pid")
}

fn wait_pid_exit(pid: i32, msg: &str) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while pid_alive(pid) {
        assert!(Instant::now() < deadline, "{msg}");
        std::thread::sleep(Duration::from_millis(15));
    }
}

#[test]
fn mic_monitor_starts_streams_retargets_preserves_dump_and_stops_cleanly() {
    let tmp = TempDir::new().expect("tempdir");
    let log_path = tmp.path().join("args.log");
    let pid_path = tmp.path().join("child.pid");
    let fake = write_fake_pw_cat(tmp.path(), &log_path, &pid_path);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");
    let svc = PipeWireService::offline();
    svc.set_pw_cat_program(fake);
    svc.set_snapshot(two_source_snapshot());

    svc.set_mic_monitor_with_runtime(rt.handle(), true, Some(51));
    assert!(svc.is_mic_monitor_active());

    let expected_51_db = linear_to_dbfs(0.25);
    let peak = wait_for_peak(&svc, 51, expected_51_db, &log_path);
    assert!((peak.normalized - normalize_dbfs(expected_51_db)).abs() < 0.02);
    let first_pid = read_pid(&pid_path);

    // A pw-dump update with no screen recorder must preserve the live monitor peak.
    let dump_parsed = ParsedPwDump {
        sources: vec![
            source_device(51, "alsa_input.mic_a", true),
            source_device(52, "alsa_input.mic_b", false),
        ],
        default_source_id: Some(51),
        routing: svc.snapshot().routing,
        ..ParsedPwDump::default()
    };
    let (after_dump, _) = svc.apply_dump(dump_parsed);
    assert!(peak_matches(&after_dump.mic_peak, 51, expected_51_db));

    // Re-targeting to source 52 replaces the subprocess and updates peak level.
    svc.set_mic_monitor_with_runtime(rt.handle(), true, Some(52));
    let _ = wait_for_peak(&svc, 52, linear_to_dbfs(0.5), &log_path);
    let second_pid = read_pid(&pid_path);
    assert_ne!(first_pid, second_pid);
    wait_pid_exit(first_pid, "first monitor subprocess must exit on retarget");

    svc.set_mic_monitor(false, None);
    assert!(!svc.is_mic_monitor_active());
    assert_eq!(svc.snapshot().mic_peak, MicPeakSnapshot::default());
    wait_pid_exit(second_pid, "monitor subprocess lingered after stop");

    let logged = std::fs::read_to_string(&log_path).expect("read args log");
    assert!(
        logged.contains("--target=510")
            && logged.contains("--target=520")
            && logged.contains(MIC_MONITOR_NODE_NAME)
    );
}

#[test]
fn mic_monitor_handles_missing_program_and_unplugged_sources_without_panic() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");

    let missing = PipeWireService::offline();
    missing.set_pw_cat_program("/nonexistent/pw-cat-missing");
    missing.set_snapshot(two_source_snapshot());
    missing.set_mic_monitor_with_runtime(rt.handle(), true, Some(51));
    std::thread::sleep(Duration::from_millis(80));
    assert!(!missing.snapshot().mic_peak.active);
    missing.stop();
    assert!(!missing.is_mic_monitor_active());

    let empty = PipeWireService::offline();
    empty.set_snapshot(PipeWireSnapshot {
        available: true,
        ..PipeWireSnapshot::default()
    });
    empty.set_mic_monitor_with_runtime(rt.handle(), true, Some(51));
    std::thread::sleep(Duration::from_millis(50));
    assert!(!empty.snapshot().mic_peak.active);
    empty.stop();
    assert!(!empty.is_mic_monitor_active());
}

#[test]
fn mic_monitor_lease_expiry_stops_and_reaps_subprocess() {
    let tmp = TempDir::new().expect("tempdir");
    let log_path = tmp.path().join("args.log");
    let pid_path = tmp.path().join("child.pid");
    let fake = write_fake_pw_cat(tmp.path(), &log_path, &pid_path);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");
    let svc = PipeWireService::offline();
    svc.set_pw_cat_program(fake);
    svc.set_mic_monitor_lease_ttl(Duration::from_millis(120));
    svc.set_snapshot(two_source_snapshot());

    svc.set_mic_monitor_with_runtime(rt.handle(), true, Some(51));
    let _ = wait_for_peak(&svc, 51, linear_to_dbfs(0.25), &log_path);
    let pid = read_pid(&pid_path);

    // Refreshing the lease keeps monitoring active past one TTL window.
    for _ in 0..3 {
        std::thread::sleep(Duration::from_millis(60));
        svc.refresh_mic_monitor_lease();
        assert!(svc.is_mic_monitor_active());
    }

    // Without refreshes, the lease expires and tears down the subprocess.
    let deadline = Instant::now() + Duration::from_secs(2);
    while svc.is_mic_monitor_active() {
        assert!(
            Instant::now() < deadline,
            "mic monitor lease did not expire"
        );
        std::thread::sleep(Duration::from_millis(15));
    }
    wait_pid_exit(pid, "monitor subprocess lingered after lease expiry");
    assert_eq!(svc.snapshot().mic_peak, MicPeakSnapshot::default());
}

#[test]
fn recorder_app_attaches_only_when_screen_recorder_targets_monitored_source() {
    let dump = serde_json::json!([
        {"id":2,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},"metadata":[
            {"subject":0,"key":"default.audio.source","value":{"name":"alsa_input.mic_a"}}
        ]},
        {"id":51,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"node.name":"alsa_input.mic_a","media.class":"Audio/Source","object.serial":510}}},
        {"id":52,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"node.name":"alsa_input.mic_b","media.class":"Audio/Source","object.serial":520}}},
        {"id":71,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"node.name":"obs-mic","media.class":"Stream/Input/Audio","application.name":"OBS","object.serial":710}}},
        {"id":90,"type":"PipeWire:Interface:Link","info":{"output-node-id":52,"input-node-id":71,"state":"active"}}
    ]);

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");
    let svc = PipeWireService::offline();
    svc.set_pw_cat_program("/nonexistent/pw-cat-missing");
    let parsed_51 = parse_pw_dump_audio(&dump.to_string()).expect("parse dump");
    let _ = svc.apply_dump(parsed_51);

    svc.set_mic_monitor_with_runtime(rt.handle(), true, Some(51));
    let (_, gen_51, _, _) = svc.mic_monitor_control();
    let mut snap_51 = svc.snapshot();
    svc.preserve_mic_monitor_peak(&mut snap_51);
    assert_eq!(svc.mic_monitor_control().1, gen_51);
    assert!(svc.begin_mic_target(gen_51, 51));
    svc.preserve_mic_monitor_peak(&mut snap_51);
    assert_eq!(snap_51.mic_peak.node_id, Some(51));
    assert_eq!(snap_51.mic_peak.recorder_app, None);

    let mut snap_52 = svc.snapshot();
    snap_52.default_source_id = Some(52);
    snap_52.mic_peak = MicPeakSnapshot::default();
    assert!(svc.begin_mic_target(gen_51, 52));
    svc.preserve_mic_monitor_peak(&mut snap_52);
    svc.stop();
    assert_eq!(snap_52.mic_peak.recorder_app, None);

    let mut snap_52_req = svc.snapshot();
    svc.set_mic_monitor_with_runtime(rt.handle(), true, Some(52));
    let (_, gen_52, _, _) = svc.mic_monitor_control();
    assert!(svc.begin_mic_target(gen_52, 52));
    svc.preserve_mic_monitor_peak(&mut snap_52_req);
    svc.stop();
    assert_eq!(snap_52_req.mic_peak.recorder_app.as_deref(), Some("OBS"));
}
