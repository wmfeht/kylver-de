// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn normalizes_dbfs_and_clamps_volume() {
    assert!((normalize_dbfs(-96.0) - 0.0).abs() < 1e-6);
    assert!((normalize_dbfs(-45.0) - 0.0).abs() < 1e-6);
    assert!((normalize_dbfs(-30.0) - 0.5).abs() < 1e-6);
    assert!((normalize_dbfs(-15.0) - 1.0).abs() < 1e-6);
    assert!((normalize_dbfs(f64::NAN) - 0.0).abs() < 1e-6);

    let loud = 32_767i16.to_le_bytes();
    assert!(pcm_s16le_peak_dbfs(&loud) > -0.1);
    assert!((pcm_s16le_peak_dbfs(&[0, 0, 0, 0]) - DBFS_SILENCE).abs() < 1e-6);

    assert_eq!(volume_to_percent(0.75), 75);
    assert_eq!(volume_to_percent(2.5), 150);
    assert_eq!(volume_to_percent(-1.0), 0);
    assert_eq!(volume_to_percent(f64::NAN), 0);
}

#[test]
fn parses_pw_dump_sinks_sources_streams_and_defaults() {
    let dump = r#"[
        {
            "id": 10,
            "type": "PipeWire:Interface:Metadata",
            "props": { "metadata.name": "default" },
            "metadata": [
                { "key": "default.audio.sink", "value": { "name": "alsa_output.speakers" } },
                { "key": "default.audio.source", "value": { "name": "alsa_input.mic" } }
            ]
        },
        {
            "id": 42,
            "type": "PipeWire:Interface:Node",
            "info": {
                "state": "running",
                "props": {
                    "node.name": "alsa_output.speakers",
                    "node.description": "Built-in Speakers",
                    "media.class": "Audio/Sink"
                },
                "params": {
                    "Props": [{ "mute": false, "channelVolumes": [0.125, 0.125] }]
                }
            }
        },
        {
            "id": 43,
            "type": "PipeWire:Interface:Node",
            "info": {
                "state": "idle",
                "props": {
                    "node.name": "alsa_input.mic",
                    "node.description": "USB Mic",
                    "media.class": "Audio/Source"
                },
                "params": {
                    "Props": [{ "mute": true, "channelVolumes": [1.0] }]
                }
            }
        },
        {
            "id": 44,
            "type": "PipeWire:Interface:Node",
            "info": {
                "state": "running",
                "props": {
                    "node.name": "spotify",
                    "media.class": "Stream/Output/Audio",
                    "application.name": "Spotify"
                }
            }
        }
    ]"#;

    let parsed = parse_pw_dump_audio(dump).expect("parse pw-dump");
    assert_eq!(parsed.sinks.len(), 1);
    assert_eq!(parsed.default_sink_id, Some(42));
    // cbrt(0.125) == 0.5 -> 50%
    assert_eq!(parsed.sinks[0].volume_pct, 50);
    assert!(parsed.sinks[0].is_default);
    assert_eq!(parsed.sources.len(), 1);
    assert_eq!(parsed.default_source_id, Some(43));
    assert!(parsed.sources[0].muted);

    let snap = build_snapshot_from_pw_dump(parsed, MicPeakSnapshot::default(), true);
    assert_eq!(snap.active_playback_apps, vec!["Spotify".to_owned()]);
    assert_eq!(snap.playback_streams().len(), 1);
    assert!(snap.default_sink().is_some());
    assert!(snap.default_source().is_some());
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
    assert_eq!(n200.sec_pid, Some(4242));
    assert!(n200.is_active_playback);
    assert!(n200.is_active_media_stream());
    assert!(!n200.is_active_video_stream);

    let s200 = parsed
        .streams
        .iter()
        .find(|s| s.id == 200)
        .expect("stream 200");
    assert_eq!(s200.sec_pid, Some(4242));

    let n201 = parsed.nodes.iter().find(|n| n.id == 201).expect("node 201");
    assert_eq!(n201.sec_pid, Some(5150));
    assert!(n201.is_active_video_stream);
    assert!(n201.is_active_media_stream());

    let n202 = parsed.nodes.iter().find(|n| n.id == 202).expect("node 202");
    assert_eq!(n202.sec_pid, Some(5150));
    assert!(n202.is_active_video_stream);
    assert!(n202.is_active_media_stream());

    let n203 = parsed.nodes.iter().find(|n| n.id == 203).expect("node 203");
    assert_eq!(n203.sec_pid, Some(5150));
    assert!(!n203.is_active_video_stream);
    assert!(!n203.is_active_media_stream());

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
