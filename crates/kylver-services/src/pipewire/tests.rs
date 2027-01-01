// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn normalizes_dbfs_and_clamps_volume() {
    for (db, expected) in [
        (-96.0, 0.0),
        (-45.0, 0.0),
        (-30.0, 0.5),
        (-15.0, 1.0),
        (f64::NAN, 0.0),
    ] {
        assert!((normalize_dbfs(db) - expected).abs() < 1e-6);
    }

    let loud = 32_767i16.to_le_bytes();
    assert!(pcm_s16le_peak_dbfs(&loud) > -0.1);
    assert!((pcm_s16le_peak_dbfs(&[0, 0, 0, 0]) - DBFS_SILENCE).abs() < 1e-6);

    assert_eq!(
        [
            volume_to_percent(0.75),
            volume_to_percent(2.5),
            volume_to_percent(-1.0),
            volume_to_percent(f64::NAN),
        ],
        [75, 150, 0, 0]
    );
}

#[test]
fn parses_pw_dump_sinks_sources_streams_and_defaults() {
    let dump = r#"[
        {"id":10,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},"metadata":[
            {"key":"default.audio.sink","value":{"name":"alsa_output.speakers"}},
            {"key":"default.audio.source","value":{"name":"alsa_input.mic"}}
        ]},
        {"id":42,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"node.name":"alsa_output.speakers","node.description":"Built-in Speakers","media.class":"Audio/Sink"},"params":{"Props":[{"mute":false,"channelVolumes":[0.125,0.125]}]}}},
        {"id":43,"type":"PipeWire:Interface:Node","info":{"state":"idle","props":{"node.name":"alsa_input.mic","node.description":"USB Mic","media.class":"Audio/Source"},"params":{"Props":[{"mute":true,"channelVolumes":[1.0]}]}}},
        {"id":44,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"node.name":"spotify","media.class":"Stream/Output/Audio","application.name":"Spotify"}}}
    ]"#;

    let parsed = parse_pw_dump_audio(dump).expect("parse pw-dump");
    // cbrt(0.125) == 0.5 -> 50%
    assert_eq!(
        (
            parsed.sinks.len(),
            parsed.default_sink_id,
            parsed.sinks[0].volume_pct,
            parsed.sinks[0].is_default,
        ),
        (1, Some(42), 50, true)
    );
    assert_eq!(
        (
            parsed.sources.len(),
            parsed.default_source_id,
            parsed.sources[0].muted,
        ),
        (1, Some(43), true)
    );

    let snap = build_snapshot_from_pw_dump(parsed, MicPeakSnapshot::default(), true);
    assert_eq!(
        (
            snap.active_playback_apps.as_slice(),
            snap.playback_streams().len(),
            snap.default_sink().is_some(),
            snap.default_source().is_some(),
        ),
        (&["Spotify".to_owned()][..], 1, true, true)
    );
}

#[test]
fn changing_default_device_keeps_sinks_and_sources_sorted_by_id() {
    let dump = |default_sink: &str, default_source: &str| {
        format!(
            r#"[
                {{"id":10,"type":"PipeWire:Interface:Metadata","props":{{"metadata.name":"default"}},"metadata":[
                    {{"key":"default.audio.sink","value":{{"name":"{default_sink}"}}}},
                    {{"key":"default.audio.source","value":{{"name":"{default_source}"}}}}
                ]}},
                {{"id":42,"type":"PipeWire:Interface:Node","info":{{"state":"running","props":{{"node.name":"sink.b","media.class":"Audio/Sink"}}}}}},
                {{"id":41,"type":"PipeWire:Interface:Node","info":{{"state":"running","props":{{"node.name":"sink.a","media.class":"Audio/Sink"}}}}}},
                {{"id":52,"type":"PipeWire:Interface:Node","info":{{"state":"running","props":{{"node.name":"src.b","media.class":"Audio/Source"}}}}}},
                {{"id":51,"type":"PipeWire:Interface:Node","info":{{"state":"running","props":{{"node.name":"src.a","media.class":"Audio/Source"}}}}}}
            ]"#
        )
    };

    let first = parse_pw_dump_audio(&dump("sink.a", "src.a")).expect("first");
    let second = parse_pw_dump_audio(&dump("sink.b", "src.b")).expect("second");
    let ids = |devs: &[AudioDevice]| devs.iter().map(|d| d.id).collect::<Vec<_>>();
    assert_eq!(ids(&first.sinks), vec![41, 42]);
    assert_eq!(ids(&second.sinks), vec![41, 42]);
    assert_eq!(ids(&first.sources), vec![51, 52]);
    assert_eq!(ids(&second.sources), vec![51, 52]);
    assert_eq!(
        (second.default_sink_id, second.default_source_id),
        (Some(42), Some(52))
    );

    let pactl_raw = r#"[
        {"index": 2, "name": "sink.b", "description": "B", "mute": false, "volume": {}, "properties": {"object.id": "42"}},
        {"index": 1, "name": "sink.a", "description": "A", "mute": false, "volume": {}, "properties": {"object.id": "41"}}
    ]"#;
    let pactl_first = parse_pactl_devices_json(pactl_raw, Some("sink.a")).expect("pactl a");
    let pactl_second = parse_pactl_devices_json(pactl_raw, Some("sink.b")).expect("pactl b");
    assert_eq!(ids(&pactl_first), vec![41, 42]);
    assert_eq!(ids(&pactl_second), vec![41, 42]);
    assert!(pactl_second[1].is_default && !pactl_second[0].is_default);
}

const CLIENT_AND_VIDEO_DUMP: &str = r#"[
        {
            "id": 100,
            "type": "PipeWire:Interface:Client",
            "info": {
                "props": {
                    "pipewire.sec.pid": 4242,
                    "application.process.id": 9999
                }
            }
        },
        {
            "id": 101,
            "type": "PipeWire:Interface:Client",
            "info": {
                "props": {
                    "pipewire.sec.pid": "5150"
                }
            }
        },
        {
            "id": 200,
            "type": "PipeWire:Interface:Node",
            "info": {
                "state": "running",
                "props": {
                    "node.name": "spotify-audio",
                    "media.class": "Stream/Output/Audio",
                    "application.name": "Spotify",
                    "client.id": 100,
                    "application.process.id": 9999
                }
            }
        },
        {
            "id": 201,
            "type": "PipeWire:Interface:Node",
            "info": {
                "state": "running",
                "props": {
                    "node.name": "obs-video-out",
                    "media.class": "Stream/Output/Video",
                    "application.name": "OBS",
                    "client.id": 101
                }
            }
        },
        {
            "id": 202,
            "type": "PipeWire:Interface:Node",
            "info": {
                "state": "running",
                "props": {
                    "node.name": "zoom-cam-in",
                    "media.class": "Stream/Input/Video",
                    "application.name": "Zoom",
                    "client.id": 101
                }
            }
        },
        {
            "id": 203,
            "type": "PipeWire:Interface:Node",
            "info": {
                "state": "idle",
                "props": {
                    "node.name": "idle-video",
                    "media.class": "Stream/Input/Video",
                    "application.name": "IdleCam",
                    "client.id": 101
                }
            }
        },
        {
            "id": 204,
            "type": "PipeWire:Interface:Node",
            "info": {
                "state": "running",
                "props": {
                    "node.name": "unverified-stream",
                    "media.class": "Stream/Output/Audio",
                    "application.name": "Spoofer",
                    "application.process.id": 7777
                }
            }
        }
    ]"#;
#[test]
fn resolves_kernel_sec_pid_via_client_id_ignoring_spoofed_application_pid_and_detects_video_streams()
 {
    let parsed = parse_pw_dump_audio(CLIENT_AND_VIDEO_DUMP).expect("parse pw-dump");
    let n200 = parsed.nodes.iter().find(|n| n.id == 200).expect("node 200");
    assert_eq!(
        (
            n200.sec_pid,
            n200.is_active_playback,
            n200.is_active_media_stream(),
            n200.is_active_video_stream,
        ),
        (Some(4242), true, true, false)
    );

    let s200 = parsed
        .streams
        .iter()
        .find(|s| s.id == 200)
        .expect("stream 200");
    assert_eq!(s200.sec_pid, Some(4242));

    let n201 = parsed.nodes.iter().find(|n| n.id == 201).expect("node 201");
    assert_eq!(
        (
            n201.sec_pid,
            n201.is_active_video_stream,
            n201.is_active_media_stream(),
        ),
        (Some(5150), true, true)
    );

    let n202 = parsed.nodes.iter().find(|n| n.id == 202).expect("node 202");
    assert_eq!(
        (
            n202.sec_pid,
            n202.is_active_video_stream,
            n202.is_active_media_stream(),
        ),
        (Some(5150), true, true)
    );

    let n203 = parsed.nodes.iter().find(|n| n.id == 203).expect("node 203");
    assert_eq!(
        (
            n203.sec_pid,
            n203.is_active_video_stream,
            n203.is_active_media_stream(),
        ),
        (Some(5150), false, false)
    );

    // Never falls back to client-supplied application.process.id.
    let n204 = parsed.nodes.iter().find(|n| n.id == 204).expect("node 204");
    assert_eq!(n204.sec_pid, None);
    let s204 = parsed
        .streams
        .iter()
        .find(|s| s.id == 204)
        .expect("stream 204");
    assert_eq!(s204.sec_pid, None);
}

#[test]
fn stream_parser_handles_split_chunks_strings_and_back_to_back_arrays() {
    let mut parser = monitor::JsonArrayStreamParser::new();
    let part1 = br#"[{"id":1,"type":"PipeWire:Interface:Node","info":{"props":{"node.description":"a]b\"[c"}}}"#;
    let part2 = br#"][{"id":2,"info":null}]"#;

    assert!(parser.push(part1).expect("part1").is_empty());
    let batches = parser.push(part2).expect("part2");
    assert_eq!(
        (
            batches.len(),
            batches[0][0]["id"].as_u64(),
            batches[1][0]["id"].as_u64(),
            batches[1][0]["info"].is_null(),
        ),
        (2, Some(1), Some(2), true)
    );
}

#[test]
fn accumulator_merges_updates_and_removes_deleted_objects() {
    let mut acc = monitor::PwDumpAccumulator::default();
    let initial: Vec<serde_json::Value> = serde_json::from_str(
        r#"[
            {"id":10,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},"metadata":[{"key":"default.audio.sink","value":{"name":"sink-a"}}]},
            {"id":42,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"node.name":"sink-a","media.class":"Audio/Sink","node.description":"Speakers"},"params":{"Props":[{"mute":false,"channelVolumes":[1.0]}]}}},
            {"id":99,"type":"PipeWire:Interface:Link","info":{"state":"active"}},
            {"id":100,"type":"PipeWire:Interface:Port","info":{"direction":"out"}}
        ]"#,
    )
    .expect("initial");
    assert!(acc.apply_batch(initial));
    let parsed = acc.parse_audio();
    assert_eq!(
        (parsed.sinks[0].volume_pct, parsed.default_sink_id),
        (100, Some(42))
    );

    let irrelevant_update: Vec<serde_json::Value> = serde_json::from_str(
        r#"[
            {"id":100,"type":"PipeWire:Interface:Port","info":null},
            {"id":101,"type":"PipeWire:Interface:Module","info":{}},
            {"id":102,"type":"PipeWire:Interface:Factory","info":{}}
        ]"#,
    )
    .expect("irrelevant");
    assert!(!acc.apply_batch(irrelevant_update));

    let link_update: Vec<serde_json::Value> = serde_json::from_str(
        r#"[{"id":99,"type":"PipeWire:Interface:Link","info":{"state":"paused"}}]"#,
    )
    .expect("link update");
    assert!(acc.apply_batch(link_update));

    let partial_update: Vec<serde_json::Value> = serde_json::from_str(
        r#"[{"id":42,"type":"PipeWire:Interface:Node","info":{"params":{"Props":[{"mute":true,"channelVolumes":[0.125]}]}}}]"#,
    )
    .expect("partial update");
    assert!(acc.apply_batch(partial_update));
    let parsed = acc.parse_audio();
    assert_eq!(
        (
            parsed.sinks.len(),
            parsed.sinks[0].name.as_str(),
            parsed.sinks[0].description.as_str(),
            parsed.sinks[0].state.as_str(),
            parsed.sinks[0].volume_pct,
            parsed.sinks[0].muted,
            parsed.default_sink_id,
        ),
        (1, "sink-a", "Speakers", "running", 50, true, Some(42))
    );

    let null_prop_removal: Vec<serde_json::Value> =
        serde_json::from_str(r#"[{"id":42,"info":{"props":{"node.description":null}}}]"#)
            .expect("null prop");
    assert!(acc.apply_batch(null_prop_removal));
    assert_eq!(acc.parse_audio().sinks[0].description, "sink-a");

    let removed_with_type: Vec<serde_json::Value> =
        serde_json::from_str(r#"[{"id":42,"type":"PipeWire:Interface:Node","info":null}]"#)
            .expect("removed with type");
    assert!(acc.apply_batch(removed_with_type));
    assert!(acc.parse_audio().sinks.is_empty());

    let duplicate_remove: Vec<serde_json::Value> =
        serde_json::from_str(r#"[{"id":42,"info":null}]"#).expect("duplicate remove");
    assert!(!acc.apply_batch(duplicate_remove));
}

#[cfg(unix)]
#[test]
fn start_streams_from_single_monitor_process_and_stops_cleanly() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let count_file = dir.path().join("spawns.txt");
    let script = dir.path().join("mock-pw-dump.sh");
    let script_body = format!(
        r#"#!/bin/sh
echo x >> "{}"
cat <<'EOF'
[{{"id":10,"type":"PipeWire:Interface:Metadata","props":{{"metadata.name":"default"}},"metadata":[{{"key":"default.audio.sink","value":{{"name":"sink-a"}}}}]}},{{"id":42,"type":"PipeWire:Interface:Node","info":{{"state":"running","props":{{"node.name":"sink-a","media.class":"Audio/Sink"}},"params":{{"Props":[{{"mute":false,"channelVolumes":[1.0]}}]}}}}}}]
EOF
sleep 0.1
cat <<'EOF'
[{{"id":42,"type":"PipeWire:Interface:Node","info":{{"state":"running","props":{{"node.name":"sink-a","media.class":"Audio/Sink"}},"params":{{"Props":[{{"mute":true,"channelVolumes":[0.125]}}]}}}}}}]
EOF
sleep 30
"#,
        count_file.display()
    );
    std::fs::write(&script, script_body).expect("write script");
    let mut perms = std::fs::metadata(&script).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).expect("chmod");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("rt");
    let svc = PipeWireService::offline_with_programs(script.to_string_lossy(), "wpctl");
    let running = Arc::new(AtomicBool::new(true));
    let (tx, rx) = std::sync::mpsc::channel();
    let task = svc.start(rt.handle(), Arc::clone(&running), move |snap| {
        let _ = tx.send(snap);
    });

    let first = rx
        .recv_timeout(std::time::Duration::from_secs(3))
        .expect("initial monitor snapshot");
    assert_eq!(first.default_sink().expect("sink").volume_pct, 100);
    assert!(svc.is_monitor_active());

    let second = rx
        .recv_timeout(std::time::Duration::from_secs(3))
        .expect("delta monitor snapshot");
    assert_eq!(second.default_sink().expect("sink").volume_pct, 50);
    assert!(second.default_sink().expect("sink").muted);

    let spawns = std::fs::read_to_string(&count_file)
        .expect("read spawn count")
        .lines()
        .count();
    assert_eq!(spawns, 1, "pw-dump --monitor must spawn only one process");

    running.store(false, Ordering::Release);
    svc.stop();
    rt.block_on(task).expect("join monitor task");
    assert!(!svc.is_monitor_active());
}

#[cfg(unix)]
#[test]
fn start_falls_back_to_polling_when_monitor_exits_without_output() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let script = dir.path().join("mock-pw-dump-no-monitor.sh");
    std::fs::write(
        &script,
        r#"#!/bin/sh
if [ "$1" = "--monitor" ]; then
    echo "pw-dump: unrecognized option '--monitor'" >&2
    exit 1
fi
cat <<'EOF'
[{"id":10,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},"metadata":[{"key":"default.audio.sink","value":{"name":"sink-b"}}]},{"id":55,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"node.name":"sink-b","media.class":"Audio/Sink"},"params":{"Props":[{"mute":false,"channelVolumes":[0.125]}]}}}]
EOF
"#,
    )
    .expect("write script");
    let mut perms = std::fs::metadata(&script).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).expect("chmod");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("rt");
    let svc = PipeWireService::offline_with_programs(script.to_string_lossy(), "wpctl");
    let running = Arc::new(AtomicBool::new(true));
    let (tx, rx) = std::sync::mpsc::channel();
    let task = svc.start(rt.handle(), Arc::clone(&running), move |snap| {
        let _ = tx.send(snap);
    });

    let snap = rx
        .recv_timeout(std::time::Duration::from_secs(6))
        .expect("fallback poll snapshot");
    assert_eq!(snap.default_sink().expect("sink").volume_pct, 50);
    assert!(!svc.is_monitor_active());

    running.store(false, Ordering::Release);
    svc.stop();
    rt.block_on(task).expect("join fallback task");
}

#[cfg(unix)]
#[test]
fn monitor_retries_after_transient_connect_failure() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let marker = dir.path().join("attempted");
    let script = dir.path().join("mock-pw-dump-transient.sh");
    let body = format!(
        r#"#!/bin/sh
if [ ! -f "{0}" ]; then
    touch "{0}"
    echo "can't connect: Host is down" >&2
    exit 1
fi
cat <<'EOF'
[{{"id":10,"type":"PipeWire:Interface:Metadata","props":{{"metadata.name":"default"}},"metadata":[{{"key":"default.audio.sink","value":{{"name":"sink-c"}}}}]}},{{"id":77,"type":"PipeWire:Interface:Node","info":{{"state":"running","props":{{"node.name":"sink-c","media.class":"Audio/Sink"}},"params":{{"Props":[{{"mute":false,"channelVolumes":[1.0]}}]}}}}}}]
EOF
sleep 30
"#,
        marker.display()
    );
    std::fs::write(&script, body).expect("write script");
    let mut perms = std::fs::metadata(&script).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).expect("chmod");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("rt");
    let svc = PipeWireService::offline_with_programs(script.to_string_lossy(), "wpctl");
    svc.inner.live.store(true, Ordering::Release);
    let running = Arc::new(AtomicBool::new(true));
    let (tx, rx) = std::sync::mpsc::channel();
    let cb: ChangeCallback = Arc::new(move |snap| {
        let _ = tx.send(snap);
    });

    let first_exit = rt.block_on(monitor::run_monitor_session(&svc, &running, &cb));
    assert_eq!(
        first_exit,
        monitor::MonitorExit::Disconnected { saw_batch: false },
        "transient connect failure must retry --monitor rather than permanently downgrade"
    );

    let svc_retry = svc.clone();
    let running_retry = Arc::clone(&running);
    let task = rt
        .spawn(async move { monitor::run_monitor_session(&svc_retry, &running_retry, &cb).await });
    let snap = rx
        .recv_timeout(std::time::Duration::from_secs(3))
        .expect("retried monitor snapshot");
    assert_eq!(snap.default_sink().expect("sink").volume_pct, 100);
    assert!(svc.is_monitor_active());

    running.store(false, Ordering::Release);
    svc.stop();
    assert_eq!(
        rt.block_on(task).expect("join retry"),
        monitor::MonitorExit::Stopped
    );
}

#[cfg(debug_assertions)]
#[test]
fn inspect_default_output_requires_an_unambiguous_observed_default_sink() {
    use serde_json::json;
    let metadata = json!({"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},
        "metadata":[{"subject":0,"key":"default.audio.sink","value":{"name":"sink"}}]});
    let sink = json!({"type":"PipeWire:Interface:Node","id":2,
        "info":{"props":{"node.name":"sink","media.class":"Audio/Sink"},
        "params":{"Props":[{"mute":false,"volume":1.0}]}}});
    let inspect = |sample: serde_json::Value| dump::inspect_default_output(&sample.to_string());
    assert_eq!(inspect(json!([metadata, sink])), Some((false, 100)));
    let mut other = metadata.clone();
    other["metadata"][0]["subject"] = json!(7);
    assert_eq!(inspect(json!([other, sink])), None);
    other["metadata"][0] = json!({"key":"default.audio.sink","value":{"name":"sink"}});
    assert_eq!(inspect(json!([other, sink])), None);
    let mut spaced = metadata.clone();
    let mut exact = sink.clone();
    exact["id"] = json!(3);
    exact["info"]["props"]["node.name"] = json!(" sink");
    exact["info"]["params"]["Props"][0]["mute"] = json!(true);
    for value in [
        json!({"name":" sink"}),
        json!(r#"{"name":" sink"}"#),
        json!(" sink"),
    ] {
        spaced["metadata"][0]["value"] = value;
        assert_eq!(inspect(json!([spaced, sink])), None);
        assert_eq!(inspect(json!([spaced, sink, exact])), Some((true, 100)));
    }
    assert_eq!(inspect(json!([sink])), None);
    assert_eq!(inspect(json!([metadata])), None);
    assert_eq!(inspect(json!([metadata, metadata, sink])), None);
    let mut duplicate = sink.clone();
    duplicate["id"] = json!(3);
    assert_eq!(inspect(json!([metadata, sink, duplicate])), None);
    for props in [
        json!([{"mute":true}]),
        json!([{"volume":1.0}]),
        json!([{"mute":false,"channelVolumes":[1.0,null]}]),
        json!([{"mute":true,"volume":1.0},{"mute":false,"volume":0.0}]),
    ] {
        let mut invalid = sink.clone();
        invalid["info"]["params"]["Props"] = props;
        assert_eq!(inspect(json!([metadata, invalid])), None);
    }
}

#[test]
fn inspect_default_output_detail_accepts_multi_props_alsa_sink() {
    use serde_json::json;

    let sink_name = "alsa_output.usb-Schiit_Audio_Schiit_Modi_3-00.analog-stereo";
    let build = |props: serde_json::Value| {
        json!([
            {"id":10,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},"metadata":[{"subject":0,"key":"default.audio.sink","value":{"name":sink_name}}]},
            {"id":57,"type":"PipeWire:Interface:Node","info":{"props":{"node.name":sink_name,"media.class":"Audio/Sink"},"params":{"Props":props}}}
        ])
        .to_string()
    };

    let raw = build(json!([
        {"volume":0.125,"mute":false,"channelVolumes":[0.125,0.125],"channelMap":["FL","FR"]},
        {"device":"hw:1,0","deviceName":"USB Audio","cardName":"Schiit Modi 3","latencyOffsetNsec":0,"params":["audio.channels",2]}
    ]));
    assert_eq!(
        dump::inspect_default_output_detail(&raw),
        Some(dump::DefaultOutputInfo {
            node_id: 57,
            device_id: format!("57:{sink_name}"),
            muted: false,
            volume_pct: 50,
        })
    );

    let split = build(json!([
        {"mute":true},
        {"channelVolumes":[1.0,1.0],"channelMap":["FL","FR"]},
        {"device":"hw:1,0","latencyOffsetNsec":0}
    ]));
    assert_eq!(
        dump::inspect_default_output_detail(&split),
        Some(dump::DefaultOutputInfo {
            node_id: 57,
            device_id: format!("57:{sink_name}"),
            muted: true,
            volume_pct: 100,
        })
    );
}

#[test]
fn inspect_default_output_detail_rejects_duplicate_mute_or_volume_props() {
    use serde_json::json;

    let cases = [
        json!([{"mute":true,"volume":1.0},{"mute":false}]),
        json!([{"mute":false,"volume":1.0},{"mute":null}]),
        json!([{"mute":false,"channelVolumes":[0.5,0.5]},{"channelVolumes":[0.5,0.5]}]),
        json!([{"mute":false,"volume":0.5},{"volume":0.5}]),
        json!([{"mute":false,"channelVolumes":[0.5,0.5]},{"volume":0.5}]),
    ];
    for props in cases {
        let raw = json!([
            {"id":10,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},"metadata":[{"subject":0,"key":"default.audio.sink","value":{"name":"sink"}}]},
            {"id":57,"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"sink","media.class":"Audio/Sink"},"params":{"Props":props}}}
        ])
        .to_string();
        assert_eq!(
            dump::inspect_default_output_detail(&raw),
            None,
            "expected None for props {props}"
        );
    }
}

#[test]
fn inspect_default_output_detail_rejects_missing_or_invalid_props() {
    use serde_json::json;

    let cases = [
        json!([]),
        json!([{"volume":1.0},{"device":"hw:1,0"}]),
        json!([{"mute":"false","volume":1.0},{"device":"hw:1,0"}]),
        json!([{"mute":1,"volume":1.0}]),
        json!([{"mute":null,"volume":1.0}]),
        json!([{"mute":false},{"device":"hw:1,0"}]),
        json!([{"mute":false,"channelVolumes":[-0.1,0.5]}]),
        json!([{"mute":false,"channelVolumes":[1.0,null]}]),
        json!([{"mute":false,"channelVolumes":[]}]),
        json!([{"mute":false,"channelVolumes":null,"volume":1.0}]),
        json!([{"mute":false,"volume":-0.1}]),
        json!([{"mute":false,"volume":1.0},null]),
        json!([{"mute":false,"volume":1.0},"bad"]),
        json!([{"mute":false,"volume":1.0},1]),
        json!([{"mute":false,"volume":1.0},[]]),
        json!([{"mute":false,"channelVolumes":[1e308,1e308]}]),
    ];
    for props in cases {
        let raw = json!([
            {"id":10,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},"metadata":[{"subject":0,"key":"default.audio.sink","value":{"name":"sink"}}]},
            {"id":57,"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"sink","media.class":"Audio/Sink"},"params":{"Props":props}}}
        ])
        .to_string();
        assert_eq!(
            dump::inspect_default_output_detail(&raw),
            None,
            "expected None for props {props}"
        );
    }

    let nan_raw = r#"[
        {"id":10,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},"metadata":[{"subject":0,"key":"default.audio.sink","value":{"name":"sink"}}]},
        {"id":57,"type":"PipeWire:Interface:Node","info":{"props":{"node.name":"sink","media.class":"Audio/Sink"},"params":{"Props":[{"mute":false,"channelVolumes":[NaN,0.5]}]}}}
    ]"#;
    assert_eq!(dump::inspect_default_output_detail(nan_raw), None);
}

#[test]
fn monitor_accumulator_ignores_noop_patches() {
    let mut acc = monitor::PwDumpAccumulator::default();
    let initial: Vec<serde_json::Value> = serde_json::from_str(
        r#"[{"id":42,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"node.name":"sink.a","media.class":"Audio/Sink"},"params":{"Props":[{"mute":false,"channelVolumes":[0.125,0.125]}]}}}]"#,
    )
    .expect("initial json");
    assert!(acc.apply_batch(initial.clone()));
    assert!(!acc.apply_batch(initial));

    let volume_patch: Vec<serde_json::Value> = serde_json::from_str(
        r#"[{"id":42,"info":{"params":{"Props":[{"mute":false,"channelVolumes":[1.0,1.0]}]}}}]"#,
    )
    .expect("volume patch");
    assert!(acc.apply_batch(volume_patch.clone()));
    assert!(!acc.apply_batch(volume_patch));
}

#[test]
fn optimistic_volume_writer_skips_post_write_dump_when_monitor_active_unless_write_fails() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let dump_log = dir.path().join("dump_count");
    let dump_script = dir.path().join("pw-dump");
    std::fs::write(
        &dump_script,
        format!(
            "#!/bin/sh\necho x >> \"{}\"\necho '[]'\n",
            dump_log.display()
        ),
    )
    .expect("write pw-dump");
    std::fs::set_permissions(&dump_script, std::fs::Permissions::from_mode(0o700))
        .expect("chmod pw-dump");

    let ok_wpctl = dir.path().join("wpctl-ok");
    std::fs::write(&ok_wpctl, "#!/bin/sh\nexit 0\n").expect("write ok wpctl");
    std::fs::set_permissions(&ok_wpctl, std::fs::Permissions::from_mode(0o700))
        .expect("chmod ok wpctl");

    let fail_wpctl = dir.path().join("wpctl-fail");
    std::fs::write(&fail_wpctl, "#!/bin/sh\nexit 1\n").expect("write fail wpctl");
    std::fs::set_permissions(&fail_wpctl, std::fs::Permissions::from_mode(0o700))
        .expect("chmod fail wpctl");

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    let svc_ok = PipeWireService::offline_with_programs(
        dump_script.to_string_lossy(),
        ok_wpctl.to_string_lossy(),
    );
    svc_ok.inner.monitor_active.store(true, Ordering::Release);
    rt.block_on(async {
        let _ = svc_ok.set_volume_optimistic(rt.handle(), 42, 0.5);
        tokio::time::sleep(std::time::Duration::from_millis(260)).await;
    });
    assert!(
        !dump_log.exists(),
        "monitor-active successful volume write must not trigger pw-dump refresh"
    );

    let svc_fail = PipeWireService::offline_with_programs(
        dump_script.to_string_lossy(),
        fail_wpctl.to_string_lossy(),
    );
    svc_fail.inner.monitor_active.store(true, Ordering::Release);
    rt.block_on(async {
        let _ = svc_fail.set_volume_optimistic(rt.handle(), 42, 0.5);
        tokio::time::sleep(std::time::Duration::from_millis(260)).await;
    });
    assert!(
        dump_log.exists(),
        "failed volume write must still trigger pw-dump refresh even while monitor is active"
    );
}

#[test]
fn extract_metadata_name_rejects_empty_and_missing_json_names() {
    use serde_json::json;

    for raw in [
        json!(r#"{"name":""}"#),
        json!(r#"{"name":"   "}"#),
        json!("{}"),
        json!({"name": ""}),
        json!({"name": "   "}),
        json!({}),
        json!("   "),
    ] {
        assert_eq!(
            dump::extract_metadata_name(Some(&raw)),
            None,
            "expected None for {raw}"
        );
    }
    assert_eq!(
        dump::extract_metadata_name(Some(&json!(r#"{"name":"sink.a"}"#))),
        Some("sink.a".to_owned())
    );
    assert_eq!(
        dump::extract_metadata_name(Some(&json!("sink.a"))),
        Some("sink.a".to_owned())
    );
    assert_eq!(dump::extract_metadata_name(None), None);
}
