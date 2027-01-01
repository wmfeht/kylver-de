// SPDX-License-Identifier: MIT

use super::*;

fn routing_dump_json() -> serde_json::Value {
    serde_json::json!([
        {"id":1,"type":"PipeWire:Interface:Client","info":{"props":{"application.name":"WirePlumber","application.process.binary":"wireplumber"}}},
        {"id":2,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},"metadata":[
            {"subject":0,"key":"default.audio.sink","value":{"name":"sink_hd600"}},
            {"subject":0,"key":"default.audio.source","value":{"name":"source_scarlett"}}
        ]},
        {"id":10,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"node.name":"sink_hd600","node.description":"HD 600","media.class":"Audio/Sink","object.serial":100}}},
        {"id":11,"type":"PipeWire:Interface:Node","info":{"state":"idle","props":{"node.name":"sink_desk","node.description":"Desk speakers","media.class":"Audio/Sink","object.serial":101}}},
        {"id":20,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"node.name":"source_scarlett","node.description":"Scarlett 2i2","media.class":"Audio/Source","object.serial":200}}},
        {"id":21,"type":"PipeWire:Interface:Node","info":{"state":"idle","props":{"node.name":"source_builtin","node.description":"Built-in mic","media.class":"Audio/Source","object.serial":201}}},
        {"id":30,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"node.name":"discord-playback","media.class":"Stream/Output/Audio","application.name":"Discord","application.id":"com.discordapp.Discord","media.role":"Communication","object.serial":300}}},
        {"id":31,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"node.name":"discord-capture","media.class":"Stream/Input/Audio","application.name":"Discord","application.id":"com.discordapp.Discord","media.role":"Communication","object.serial":301}}},
        {"id":32,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"node.name":"locked-stream","media.class":"Stream/Output/Audio","application.name":"Locked","node.dont-reconnect":true,"object.serial":302}}},
        {"id":40,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"node.name":"easyeffects-sink","node.description":"EasyEffects","media.class":"Audio/Filter","object.serial":400}}},
        {"id":33,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"node.name":"external-stream","media.class":"Stream/Output/Audio","application.name":"External","object.serial":303}}},
        {"id":50,"type":"PipeWire:Interface:Link","info":{"output-node-id":30,"input-node-id":10,"state":"active"}},
        {"id":51,"type":"PipeWire:Interface:Link","info":{"output-node-id":30,"input-node-id":10,"state":"active"}},
        {"id":52,"type":"PipeWire:Interface:Link","info":{"output-node-id":20,"input-node-id":31,"state":"active"}},
        {"id":53,"type":"PipeWire:Interface:Link","info":{"output-node-id":33,"input-node-id":40,"state":"active"}}
    ])
}

fn minimal_discord_dump() -> serde_json::Value {
    serde_json::json!([
        {"id":1,"type":"PipeWire:Interface:Client","info":{"props":{"application.name":"WirePlumber"}}},
        {"id":2,"type":"PipeWire:Interface:Metadata","props":{"metadata.name":"default"},"metadata":[
            {"subject":0,"key":"default.audio.sink","value":{"name":"sink_hd600"}}
        ]},
        {"id":10,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"node.name":"sink_hd600","node.description":"HD 600","media.class":"Audio/Sink","object.serial":100}}},
        {"id":11,"type":"PipeWire:Interface:Node","info":{"state":"idle","props":{"node.name":"sink_desk","node.description":"Desk speakers","media.class":"Audio/Sink","object.serial":101}}},
        {"id":30,"type":"PipeWire:Interface:Node","info":{"state":"running","props":{"node.name":"discord-playback","media.class":"Stream/Output/Audio","application.name":"Discord","application.id":"com.discordapp.Discord","media.role":"Communication","object.serial":300}}},
        {"id":50,"type":"PipeWire:Interface:Link","info":{"output-node-id":30,"input-node-id":10,"state":"active"}}
    ])
}

#[test]
fn parses_links_collapses_channels_and_matches_monitor_projection() {
    let initial = routing_dump_json();
    let full = parse_pw_dump_audio(&initial.to_string()).expect("parse full dump");
    assert!(full.routing.has_link_topology);
    assert!(full.routing.capabilities.stream_routing);
    assert!(full.routing.capabilities.wireplumber_active);
    assert_eq!(
        full.routing.stream_meta[&30].observed_route,
        ObservedRoute::Direct {
            device_id: 10,
            device_serial: Some(100),
        }
    );
    assert_eq!(
        full.routing.stream_meta[&31].observed_route,
        ObservedRoute::Direct {
            device_id: 20,
            device_serial: Some(200),
        }
    );
    assert_eq!(
        full.routing.stream_meta[&32].observed_route,
        ObservedRoute::Unlinked
    );
    assert!(full.routing.stream_meta[&32].immovable_reason.is_some());
    assert_eq!(
        full.routing.stream_meta[&33].observed_route,
        ObservedRoute::External {
            target_node_id: 40,
            target_name: "EasyEffects".to_owned(),
        }
    );
    let collapsed = full
        .routing
        .links
        .iter()
        .find(|l| l.output_node_id == 30 && l.input_node_id == 10)
        .expect("collapsed stereo link");
    assert_eq!(collapsed.channel_count, 2);

    let mut acc = monitor::PwDumpAccumulator::default();
    assert!(acc.apply_batch(initial.as_array().expect("array").clone()));
    assert_eq!(acc.parse_audio(), full);

    let link_swap = serde_json::json!([
        {"id":50,"info":null},
        {"id":51,"info":null},
        {"id":54,"type":"PipeWire:Interface:Link","info":{"output-node-id":30,"input-node-id":11,"state":"active"}}
    ]);
    assert!(acc.apply_batch(link_swap.as_array().expect("array").clone()));
    assert_eq!(
        acc.parse_audio().routing.stream_meta[&30].observed_route,
        ObservedRoute::Direct {
            device_id: 11,
            device_serial: Some(101),
        }
    );
}

#[test]
fn move_validation_and_dedup_obey_identity_rules() {
    let dir = tempfile::tempdir().expect("tempdir");
    let svc = PipeWireService::offline_with_route_store(dir.path().join("audio-routes.toml"));
    let parsed = parse_pw_dump_audio(&minimal_discord_dump().to_string()).expect("parse");
    let (snap, _) = svc.apply_dump(parsed);
    let stream_h = snap.stream_handle(30).expect("stream handle");
    let hd600_h = snap.device_handle(10).expect("hd600 handle");
    let desk_h = snap.device_handle(11).expect("desk handle");

    let stale_req = AudioMoveRequest {
        request_id: "req-stale".to_owned(),
        direction: AudioStreamDirection::Playback,
        stream: AudioObjectHandle {
            generation: stream_h.generation + 1,
            ..stream_h
        },
        expected_device: Some(hd600_h),
        target_device: desk_h,
    };
    assert!(matches!(
        validate_move_request(&snap, &stale_req),
        Err((AudioMoveErrorCode::StaleGeneration, _, _))
    ));

    let bad_serial = AudioMoveRequest {
        request_id: "req-serial".to_owned(),
        direction: AudioStreamDirection::Playback,
        stream: AudioObjectHandle {
            object_serial: Some(999),
            ..stream_h
        },
        expected_device: Some(hd600_h),
        target_device: desk_h,
    };
    assert!(matches!(
        validate_move_request(&snap, &bad_serial),
        Err((AudioMoveErrorCode::SerialMismatch, _, _))
    ));

    let rt = tokio::runtime::Runtime::new().expect("rt");
    let move_req = AudioMoveRequest {
        request_id: "req-1".to_owned(),
        direction: AudioStreamDirection::Playback,
        stream: stream_h,
        expected_device: Some(hd600_h),
        target_device: desk_h,
    };
    let out1 = rt.block_on(svc.move_stream(&move_req));
    assert_eq!(out1.status, AudioMoveStatus::Accepted);
    assert_eq!(
        out1.observed_route,
        ObservedRoute::Direct {
            device_id: 11,
            device_serial: Some(101),
        }
    );
    assert_eq!(rt.block_on(svc.move_stream(&move_req)), out1);
}

#[test]
fn saved_routes_persist_restore_once_per_stream_and_forget() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store_path = dir.path().join("audio-routes.toml");
    let svc = PipeWireService::offline_with_route_store(store_path.clone());
    let raw = minimal_discord_dump().to_string();
    let (snap, _) = svc.apply_dump(parse_pw_dump_audio(&raw).expect("parse"));

    let key = snap.routing.stream_meta[&30]
        .stable_route_key(AudioStreamDirection::Playback)
        .expect("stable route key");
    let saved = svc
        .apply_remember_routes(&RememberRouteRequest {
            updates: vec![RememberRouteUpdate {
                key,
                target: Some(SavedAudioDeviceTarget {
                    device_key: "sink_desk".to_owned(),
                    port: None,
                    last_known_label: "Desk speakers".to_owned(),
                }),
            }],
        })
        .expect("save route");
    assert_eq!(saved.len(), 1);

    let reloaded = PipeWireService::offline_with_route_store(store_path);
    assert_eq!(reloaded.saved_routes().len(), 1);
    let (restart_snap, _) = reloaded.apply_dump(parse_pw_dump_audio(&raw).expect("parse restart"));
    let restores = reloaded.plan_saved_route_restores(&restart_snap);
    assert_eq!(restores.len(), 1);
    assert_eq!(restores[0].target_device.node_id, 11);
    assert!(reloaded.plan_saved_route_restores(&restart_snap).is_empty());
    assert!(
        reloaded
            .forget_device_routes("sink_desk")
            .expect("forget")
            .is_empty()
    );
}

#[test]
fn empty_device_key_never_matches_unnamed_device() {
    let raw = r#"[
        {
            "id": 40,
            "type": "PipeWire:Interface:Node",
            "info": {
                "state": "running",
                "props": {
                    "node.name": "",
                    "media.class": "Audio/Sink"
                },
                "params": { "Props": [{ "mute": false, "channelVolumes": [0.5, 0.5] }] }
            }
        }
    ]"#;
    let parsed = parse_pw_dump_audio(raw).expect("parse unnamed sink");
    let snap = build_snapshot_from_pw_dump(parsed, MicPeakSnapshot::default(), true);
    for bad_key in ["", "   "] {
        let target = SavedAudioDeviceTarget {
            device_key: bad_key.to_owned(),
            port: None,
            last_known_label: String::new(),
        };
        assert_eq!(
            resolve_saved_device_target(&snap, AudioStreamDirection::Playback, &target),
            DeviceTargetResolution::Missing
        );
    }
}
