// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;

use super::preferences::{AudioRouteStore, DeviceTargetResolution, resolve_saved_device_target};
use super::routing::{
    AudioMoveErrorCode, AudioMoveOutcome, AudioMoveRequest, AudioMoveStatus, AudioObjectHandle,
    ObservedAudioLink, ObservedRoute, RememberRouteRequest, SavedAudioRoute, ValidatedMovePlan,
    validate_move_request,
};
use super::{AudioStream, AudioStreamDirection, AudioTool, PipeWireService, PipeWireSnapshot};
use crate::ServiceError;

const MAX_SEEN_MOVE_REQUESTS: usize = 64;

#[derive(Default)]
pub(super) struct MoveRequestLedger {
    order: VecDeque<String>,
    outcomes: HashMap<String, AudioMoveOutcome>,
}

impl MoveRequestLedger {
    fn get(&self, request_id: &str) -> Option<&AudioMoveOutcome> {
        self.outcomes.get(request_id)
    }

    fn record(&mut self, outcome: AudioMoveOutcome) {
        if self.outcomes.contains_key(&outcome.request_id) {
            self.outcomes.insert(outcome.request_id.clone(), outcome);
            return;
        }
        if self.order.len() >= MAX_SEEN_MOVE_REQUESTS
            && let Some(oldest) = self.order.pop_front()
        {
            self.outcomes.remove(&oldest);
        }
        self.order.push_back(outcome.request_id.clone());
        self.outcomes.insert(outcome.request_id.clone(), outcome);
    }
}

struct MoveDispatch {
    stream_id: u32,
    target_property_value: String,
    initial_observed: ObservedRoute,
}

impl PipeWireService {
    #[must_use]
    pub fn offline_with_route_store(path: PathBuf) -> Self {
        let svc = Self::offline();
        svc.set_route_store_path(path);
        svc
    }

    pub fn set_route_store_path(&self, path: PathBuf) {
        self.mutate_route_store(|store| {
            *store = AudioRouteStore::load_best_effort(path);
            Ok(())
        })
        .ok();
    }

    #[must_use]
    pub fn saved_routes(&self) -> Vec<SavedAudioRoute> {
        self.inner
            .route_store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .list()
    }

    pub fn apply_remember_routes(
        &self,
        req: &RememberRouteRequest,
    ) -> Result<Vec<SavedAudioRoute>, ServiceError> {
        self.mutate_route_store(|store| store.apply_request(req))
    }

    pub fn forget_device_routes(
        &self,
        device_key: &str,
    ) -> Result<Vec<SavedAudioRoute>, ServiceError> {
        self.mutate_route_store(|store| store.forget_device(device_key))
    }

    fn mutate_route_store<T>(
        &self,
        op: impl FnOnce(&mut AudioRouteStore) -> Result<T, ServiceError>,
    ) -> Result<T, ServiceError> {
        let result = {
            let mut store = self
                .inner
                .route_store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            op(&mut store)?
        };
        self.sync_saved_routes_into_snapshot();
        Ok(result)
    }

    fn sync_saved_routes_into_snapshot(&self) {
        let saved = self.saved_routes();
        let next = {
            let mut guard = self
                .inner
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.routing.saved_routes = saved;
            guard.routing.capabilities.remember_routes = true;
            guard.clone()
        };
        let callback = self
            .inner
            .on_change
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(cb) = callback {
            cb(next);
        }
    }

    #[must_use]
    pub fn plan_saved_route_restores(&self, snapshot: &PipeWireSnapshot) -> Vec<AudioMoveRequest> {
        if !snapshot.available || !snapshot.routing.capabilities.stream_routing {
            return Vec::new();
        }
        let active_handles: HashSet<AudioObjectHandle> = snapshot
            .streams
            .iter()
            .filter_map(|s| snapshot.stream_handle(s.id))
            .collect();
        let mut evaluated = self
            .inner
            .evaluated_restore_streams
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        evaluated.retain(|h| active_handles.contains(h));

        let store = self
            .inner
            .route_store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut requests = Vec::new();
        for stream in &snapshot.streams {
            let Some(handle) = snapshot.stream_handle(stream.id) else {
                continue;
            };
            if evaluated.insert(handle)
                && let Some(req) = build_restore_request(snapshot, &store, stream, handle)
            {
                requests.push(req);
            }
        }
        requests
    }

    pub async fn move_stream(&self, req: &AudioMoveRequest) -> AudioMoveOutcome {
        if let Some(prev) = self
            .inner
            .seen_moves
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&req.request_id)
            .cloned()
        {
            return prev;
        }

        let snapshot = if self.is_live() {
            self.refresh_now().await.unwrap_or_else(|_| self.snapshot())
        } else {
            self.snapshot()
        };

        let outcome = match validate_move_request(&snapshot, req) {
            Ok(ValidatedMovePlan::AlreadyAtTarget { observed_route }) => AudioMoveOutcome {
                request_id: req.request_id.clone(),
                status: AudioMoveStatus::Unchanged,
                observed_route,
            },
            Ok(ValidatedMovePlan::Dispatch {
                stream_id,
                target_property_value,
                observed_route,
            }) => {
                self.dispatch_move(
                    req,
                    MoveDispatch {
                        stream_id,
                        target_property_value,
                        initial_observed: observed_route,
                    },
                )
                .await
            }
            Err((code, message, observed_route)) => AudioMoveOutcome {
                request_id: req.request_id.clone(),
                status: AudioMoveStatus::Failed { code, message },
                observed_route,
            },
        };

        self.inner
            .seen_moves
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record(outcome.clone());
        outcome
    }

    async fn dispatch_move(&self, req: &AudioMoveRequest, plan: MoveDispatch) -> AudioMoveOutcome {
        if !self.is_live() {
            return self.apply_offline_move(req);
        }
        let stream_arg = plan.stream_id.to_string();
        let args = [
            "-n",
            "default",
            stream_arg.as_str(),
            "target.object",
            plan.target_property_value.as_str(),
        ];
        match super::run_audio_tool_checked(
            AudioTool::Metadata,
            &self.inner.pw_metadata_program,
            &args,
        )
        .await
        {
            Ok(()) => {
                let latest = self.refresh_now().await.unwrap_or_else(|_| self.snapshot());
                AudioMoveOutcome {
                    request_id: req.request_id.clone(),
                    status: AudioMoveStatus::Accepted,
                    observed_route: latest.stream_route(plan.stream_id),
                }
            }
            Err(err) => AudioMoveOutcome {
                request_id: req.request_id.clone(),
                status: AudioMoveStatus::Failed {
                    code: AudioMoveErrorCode::CommandFailed,
                    message: err.to_string(),
                },
                observed_route: plan.initial_observed,
            },
        }
    }

    fn apply_offline_move(&self, req: &AudioMoveRequest) -> AudioMoveOutcome {
        let mut snap = self.snapshot();
        let target_serial = snap
            .routing
            .device_meta
            .get(&req.target_device.node_id)
            .and_then(|m| m.object_serial);
        let new_route = ObservedRoute::Direct {
            device_id: req.target_device.node_id,
            device_serial: target_serial,
        };
        if let Some(meta) = snap.routing.stream_meta.get_mut(&req.stream.node_id) {
            meta.observed_route = new_route.clone();
        }
        snap.routing.links.retain(|l| match req.direction {
            AudioStreamDirection::Playback => l.output_node_id != req.stream.node_id,
            AudioStreamDirection::Record => l.input_node_id != req.stream.node_id,
        });
        let (out_id, in_id) = match req.direction {
            AudioStreamDirection::Playback => (req.stream.node_id, req.target_device.node_id),
            AudioStreamDirection::Record => (req.target_device.node_id, req.stream.node_id),
        };
        snap.routing.links.push(ObservedAudioLink {
            output_node_id: out_id,
            input_node_id: in_id,
            channel_count: 2,
        });
        self.publish_snapshot(snap);
        AudioMoveOutcome {
            request_id: req.request_id.clone(),
            status: AudioMoveStatus::Accepted,
            observed_route: new_route,
        }
    }
}

fn is_stream_restorable(meta: &super::routing::AudioStreamRouting) -> bool {
    meta.immovable_reason.is_none() && !meta.explicit_target && !meta.observed_route.is_read_only()
}

fn build_restore_request(
    snapshot: &PipeWireSnapshot,
    store: &AudioRouteStore,
    stream: &AudioStream,
    stream_handle: AudioObjectHandle,
) -> Option<AudioMoveRequest> {
    let meta = snapshot.routing.stream_meta.get(&stream.id)?;
    if !is_stream_restorable(meta) {
        return None;
    }
    let key = meta.stable_route_key(stream.direction)?;
    let saved_target = store.get(&key)?;
    let DeviceTargetResolution::Matched(target_dev) =
        resolve_saved_device_target(snapshot, stream.direction, saved_target)
    else {
        return None;
    };
    if meta.observed_route.direct_device_id() == Some(target_dev.id) {
        return None;
    }
    let expected_device =
        expected_handle_from_route(&meta.observed_route, snapshot.routing.generation)?;
    let target_device = snapshot.device_handle(target_dev.id)?;
    Some(AudioMoveRequest {
        request_id: format!(
            "restore-{}-{}-{}",
            stream_handle.generation,
            stream_handle.node_id,
            stream_handle.object_serial.unwrap_or(0)
        ),
        direction: stream.direction,
        stream: stream_handle,
        expected_device,
        target_device,
    })
}

fn expected_handle_from_route(
    route: &ObservedRoute,
    generation: u64,
) -> Option<Option<AudioObjectHandle>> {
    match *route {
        ObservedRoute::Direct {
            device_id,
            device_serial,
        } => Some(Some(AudioObjectHandle {
            generation,
            node_id: device_id,
            object_serial: device_serial,
        })),
        ObservedRoute::Unlinked => Some(None),
        ObservedRoute::Multiple { .. }
        | ObservedRoute::External { .. }
        | ObservedRoute::Unknown => None,
    }
}
