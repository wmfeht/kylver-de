// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::fs;

use kylver_services::pipewire::{
    AudioDevice, AudioMoveErrorCode, AudioMoveRequest, AudioMoveStatus, AudioObjectHandle,
    AudioRouteStore, AudioStreamDirection, DeviceTargetResolution, PipeWireSnapshot,
    RememberRouteRequest, RememberRouteUpdate, SavedAudioDeviceTarget, SavedAudioRouteKey,
    resolve_saved_device_target, validate_move_request,
};
use tear_host::Failure;

use super::PwApp;

pub(super) struct RememberSpec {
    pub app_id: String,
    pub direction: AudioStreamDirection,
    pub role_discriminator: String,
    pub device_key: Option<String>,
    pub port: Option<String>,
}

pub(super) struct MoveSpec {
    pub request_id: String,
    pub stream_id: u32,
    pub target_id: u32,
    pub direction: AudioStreamDirection,
    pub stale_gen: bool,
    pub wrong_serial: bool,
    pub wrong_expected: bool,
}

pub(super) fn remember(app: &mut PwApp, spec: RememberSpec) {
    let key = SavedAudioRouteKey {
        app_id: spec.app_id.clone(),
        direction: spec.direction,
        role_discriminator: spec.role_discriminator,
    };
    let target = spec.device_key.map(|dk| SavedAudioDeviceTarget {
        device_key: dk,
        port: spec.port,
        last_known_label: "Label".to_owned(),
    });
    let req = RememberRouteRequest {
        updates: vec![RememberRouteUpdate {
            key: key.clone(),
            target: target.clone(),
        }],
    };
    let valid = !spec.app_id.trim().is_empty()
        && target
            .as_ref()
            .is_none_or(|t| !t.device_key.trim().is_empty());

    let store_res = app.store.apply_request(&req);
    let svc_res = app.service.apply_remember_routes(&req);
    if !valid {
        if store_res.is_ok() || svc_res.is_ok() {
            app.err = Some((
                "remember-route-invalid-rejected".to_owned(),
                format!("invalid route update unexpectedly accepted: {req:?}"),
            ));
        }
        return;
    }
    if let Err(e) = store_res.and(svc_res) {
        app.err = Some(("remember-route-ok".to_owned(), format!("{e}")));
        return;
    }
    apply_model_route(&mut app.expected_routes, key, target);
}

fn apply_model_route(
    routes: &mut BTreeMap<SavedAudioRouteKey, SavedAudioDeviceTarget>,
    key: SavedAudioRouteKey,
    target: Option<SavedAudioDeviceTarget>,
) {
    match target {
        Some(t) => {
            routes.insert(key, t);
        }
        None => {
            routes.remove(&key);
        }
    }
}

pub(super) fn forget_device(app: &mut PwApp, device_key: &str) {
    let res = app
        .store
        .forget_device(device_key)
        .and(app.service.forget_device_routes(device_key));
    if let Err(e) = res {
        app.err = Some(("forget-device-ok".to_owned(), format!("{e}")));
        return;
    }
    let needle = device_key.trim();
    if !needle.is_empty() {
        app.expected_routes.retain(|_, t| t.device_key != needle);
    }
}

pub(super) fn reload_store(app: &mut PwApp, corrupt_disk: bool) {
    if corrupt_disk {
        check_corrupt_reload(app);
        return;
    }
    match AudioRouteStore::load_from_path(app.store_path.clone()) {
        Ok(reloaded) => {
            if reloaded.list() != app.store.list() {
                app.err = Some((
                    "route-store-reload-roundtrip".to_owned(),
                    format!(
                        "reloaded routes {:?} != in-memory {:?}",
                        reloaded.list(),
                        app.store.list()
                    ),
                ));
            }
            app.store = reloaded;
        }
        Err(e) => app.err = Some(("route-store-reload-ok".to_owned(), format!("{e}"))),
    }
}

fn check_corrupt_reload(app: &mut PwApp) {
    let bad_path = app._tmp.path().join("corrupt-routes.toml");
    if fs::write(&bad_path, "[[[broken toml").is_err() {
        return;
    }
    let recovered = AudioRouteStore::load_best_effort(bad_path);
    if !recovered.list().is_empty() {
        app.err = Some((
            "corrupt-route-store-empty".to_owned(),
            "corrupt route store did not recover to empty".to_owned(),
        ));
    }
}

fn device_matches_target(
    snap: &PipeWireSnapshot,
    dev: &AudioDevice,
    device_key: &str,
    port: Option<&str>,
) -> bool {
    let Some(meta) = snap.routing.device_meta.get(&dev.id) else {
        return false;
    };
    if device_key.trim().is_empty() || meta.device_key != device_key {
        return false;
    }
    match port.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => meta
            .port_key
            .as_deref()
            .or(dev.active_port.as_deref())
            .is_some_and(|actual| actual == p),
        None => true,
    }
}

pub(super) fn check_resolve(
    app: &mut PwApp,
    direction: AudioStreamDirection,
    device_key: &str,
    port: Option<String>,
) {
    let snap = app.service.snapshot();
    let target = SavedAudioDeviceTarget {
        device_key: device_key.to_owned(),
        port: port.clone(),
        last_known_label: String::new(),
    };
    let r1 = resolve_saved_device_target(&snap, direction, &target);
    let r2 = resolve_saved_device_target(&snap, direction, &target);
    if r1 != r2 {
        app.err = Some((
            "resolve-target-deterministic".to_owned(),
            "resolve_saved_device_target was non-deterministic".to_owned(),
        ));
        return;
    }
    let devices = match direction {
        AudioStreamDirection::Playback => &snap.sinks,
        AudioStreamDirection::Record => &snap.sources,
    };
    let manual_count = devices
        .iter()
        .filter(|d| device_matches_target(&snap, d, device_key, port.as_deref()))
        .count();
    let matches_oracle = matches!(
        (manual_count, &r1),
        (0, DeviceTargetResolution::Missing)
            | (1, DeviceTargetResolution::Matched(_))
            | (2.., DeviceTargetResolution::Ambiguous)
    );
    if !matches_oracle {
        app.err = Some((
            "resolve-target-matches-oracle".to_owned(),
            format!("manual_count={manual_count} disagreed with {r1:?}"),
        ));
    }
}

fn build_move_request(snap: &PipeWireSnapshot, spec: &MoveSpec) -> AudioMoveRequest {
    let generation = if spec.stale_gen {
        snap.routing.generation.wrapping_add(7)
    } else {
        snap.routing.generation
    };
    let stream = snap
        .stream_handle(spec.stream_id)
        .map(|mut h| {
            h.generation = generation;
            if spec.wrong_serial {
                h.object_serial = Some(999_999);
            }
            h
        })
        .unwrap_or(AudioObjectHandle {
            generation,
            node_id: spec.stream_id,
            object_serial: None,
        });
    let target_device = snap
        .device_handle(spec.target_id)
        .map(|mut h| {
            h.generation = generation;
            h
        })
        .unwrap_or(AudioObjectHandle {
            generation,
            node_id: spec.target_id,
            object_serial: None,
        });
    let expected_device = expected_move_device(snap, spec, generation);
    AudioMoveRequest {
        request_id: spec.request_id.clone(),
        direction: spec.direction,
        stream,
        expected_device,
        target_device,
    }
}

fn expected_move_device(
    snap: &PipeWireSnapshot,
    spec: &MoveSpec,
    generation: u64,
) -> Option<AudioObjectHandle> {
    if spec.wrong_expected {
        return Some(AudioObjectHandle {
            generation,
            node_id: 9999,
            object_serial: None,
        });
    }
    snap.stream_route(spec.stream_id)
        .direct_device_id()
        .and_then(|id| snap.device_handle(id))
        .map(|mut h| {
            h.generation = generation;
            h
        })
}

fn expect_stale_gen_rejection(
    snap: &PipeWireSnapshot,
    req: &AudioMoveRequest,
    stale: bool,
) -> bool {
    stale
        && snap.available
        && snap.routing.capabilities.stream_routing
        && !req.request_id.trim().is_empty()
}

pub(super) fn move_stream(app: &mut PwApp, spec: MoveSpec) {
    let snap = app.service.snapshot();
    let req = build_move_request(&snap, &spec);
    let validated = validate_move_request(&snap, &req);
    if expect_stale_gen_rejection(&snap, &req, spec.stale_gen)
        && !matches!(validated, Err((AudioMoveErrorCode::StaleGeneration, ..)))
    {
        app.err = Some((
            "stale-generation-rejected".to_owned(),
            format!("stale generation not rejected: {validated:?}"),
        ));
        return;
    }

    let first = app.rt.block_on(app.service.move_stream(&req));
    let replay = app.rt.block_on(app.service.move_stream(&req));
    if first != replay {
        app.err = Some((
            "move-stream-idempotent".to_owned(),
            format!("replayed move_stream disagreed: {first:?} vs {replay:?}"),
        ));
        return;
    }
    if matches!(first.status, AudioMoveStatus::Accepted)
        && first.observed_route.direct_device_id() != Some(spec.target_id)
    {
        app.err = Some((
            "move-stream-applied-target".to_owned(),
            format!("accepted offline move did not point to target: {first:?}"),
        ));
    }
}

pub(super) fn check_plan_restores(app: &mut PwApp) {
    let snap = app.service.snapshot();
    let planned = app.service.plan_saved_route_restores(&snap);
    for req in &planned {
        if let Err((code, msg, _)) = validate_move_request(&snap, req) {
            app.err = Some((
                "restore-plan-valid".to_owned(),
                format!("planned restore failed validation ({code:?}): {msg}"),
            ));
            return;
        }
    }
    let second = app.service.plan_saved_route_restores(&snap);
    if !second.is_empty() {
        app.err = Some((
            "restore-plan-once-per-stream".to_owned(),
            format!("second plan_saved_route_restores re-emitted: {second:?}"),
        ));
    }
}

pub(super) fn check_invariants(app: &PwApp) -> Result<(), Failure> {
    let actual: BTreeMap<_, _> = app
        .store
        .list()
        .into_iter()
        .map(|r| (r.key, r.target))
        .collect();
    if actual != app.expected_routes {
        return Err(Failure::assert(
            "route-store-matches-model",
            format!("store {actual:?} != model {:?}", app.expected_routes),
        ));
    }
    let svc_actual: BTreeMap<_, _> = app
        .service
        .saved_routes()
        .into_iter()
        .map(|r| (r.key, r.target))
        .collect();
    if svc_actual != app.expected_routes {
        return Err(Failure::assert(
            "service-routes-match-model",
            format!(
                "service routes {svc_actual:?} != model {:?}",
                app.expected_routes
            ),
        ));
    }
    Ok(())
}
