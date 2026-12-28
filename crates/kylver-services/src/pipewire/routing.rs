// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{AudioDevice, AudioStream, AudioStreamDirection, PipeWireSnapshot};

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
pub struct AudioObjectHandle {
    pub generation: u64,
    pub node_id: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object_serial: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioRoutingCapabilities {
    pub stream_routing: bool,
    pub targeted_test_sound: bool,
    pub remember_routes: bool,
    pub wireplumber_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ObservedRoute {
    Direct {
        device_id: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device_serial: Option<u64>,
    },
    Unlinked,
    Multiple {
        device_ids: Vec<u32>,
    },
    External {
        target_node_id: u32,
        target_name: String,
    },
    #[default]
    Unknown,
}

impl ObservedRoute {
    #[must_use]
    pub const fn direct_device_id(&self) -> Option<u32> {
        match self {
            Self::Direct { device_id, .. } => Some(*device_id),
            Self::Unlinked | Self::Multiple { .. } | Self::External { .. } | Self::Unknown => None,
        }
    }

    #[must_use]
    pub const fn is_read_only(&self) -> bool {
        matches!(
            self,
            Self::Multiple { .. } | Self::External { .. } | Self::Unknown
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedAudioLink {
    pub output_node_id: u32,
    pub input_node_id: u32,
    pub channel_count: u16,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioDeviceIdentity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object_serial: Option<u64>,
    pub device_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port_key: Option<String>,
    pub can_test_sound: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioStreamRouting {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object_serial: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_discriminator: Option<String>,
    pub explicit_target: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub immovable_reason: Option<String>,
    pub observed_route: ObservedRoute,
}

impl AudioStreamRouting {
    #[must_use]
    pub fn stable_route_key(&self, direction: AudioStreamDirection) -> Option<SavedAudioRouteKey> {
        let app_id = self
            .app_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let role = self
            .stream_discriminator
            .as_deref()
            .or(self.media_role.as_deref())
            .map(str::trim)
            .unwrap_or("")
            .to_owned();
        Some(SavedAudioRouteKey {
            app_id: app_id.to_owned(),
            direction,
            role_discriminator: role,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SavedAudioRouteKey {
    pub app_id: String,
    pub direction: AudioStreamDirection,
    #[serde(default)]
    pub role_discriminator: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedAudioDeviceTarget {
    pub device_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<String>,
    #[serde(default)]
    pub last_known_label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedAudioRoute {
    pub key: SavedAudioRouteKey,
    pub target: SavedAudioDeviceTarget,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RememberRouteUpdate {
    pub key: SavedAudioRouteKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<SavedAudioDeviceTarget>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RememberRouteRequest {
    pub updates: Vec<RememberRouteUpdate>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioMoveRequest {
    pub request_id: String,
    pub direction: AudioStreamDirection,
    pub stream: AudioObjectHandle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_device: Option<AudioObjectHandle>,
    pub target_device: AudioObjectHandle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AudioMoveErrorCode {
    Unsupported,
    StaleGeneration,
    StreamNotFound,
    DeviceNotFound,
    SerialMismatch,
    DirectionMismatch,
    ExpectedRouteMismatch,
    StreamImmovable,
    CommandFailed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum AudioMoveStatus {
    Accepted,
    Unchanged,
    Failed {
        code: AudioMoveErrorCode,
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioMoveOutcome {
    pub request_id: String,
    pub status: AudioMoveStatus,
    #[serde(default)]
    pub observed_route: ObservedRoute,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioRoutingSnapshot {
    pub generation: u64,
    pub capabilities: AudioRoutingCapabilities,
    pub has_link_topology: bool,
    pub links: Vec<ObservedAudioLink>,
    pub device_meta: BTreeMap<u32, AudioDeviceIdentity>,
    pub stream_meta: BTreeMap<u32, AudioStreamRouting>,
    pub saved_routes: Vec<SavedAudioRoute>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValidatedMovePlan {
    AlreadyAtTarget {
        observed_route: ObservedRoute,
    },
    Dispatch {
        stream_id: u32,
        target_property_value: String,
        observed_route: ObservedRoute,
    },
}

pub fn validate_move_request(
    snapshot: &PipeWireSnapshot,
    req: &AudioMoveRequest,
) -> Result<ValidatedMovePlan, (AudioMoveErrorCode, String, ObservedRoute)> {
    if !snapshot.available || !snapshot.routing.capabilities.stream_routing {
        let reason = snapshot
            .routing
            .capabilities
            .unavailable_reason
            .clone()
            .unwrap_or_else(|| "Per-stream audio routing is unavailable".to_owned());
        return Err((
            AudioMoveErrorCode::Unsupported,
            reason,
            ObservedRoute::Unknown,
        ));
    }
    if req.request_id.trim().is_empty() {
        return Err((
            AudioMoveErrorCode::CommandFailed,
            "Audio move request requires a request ID".to_owned(),
            ObservedRoute::Unknown,
        ));
    }
    check_generation(snapshot.routing.generation, req)?;

    let stream = snapshot
        .streams
        .iter()
        .find(|s| s.id == req.stream.node_id)
        .ok_or_else(|| {
            (
                AudioMoveErrorCode::StreamNotFound,
                format!("Audio stream {} is no longer active", req.stream.node_id),
                ObservedRoute::Unknown,
            )
        })?;
    let stream_meta = snapshot.routing.stream_meta.get(&stream.id);
    let observed_route = stream_meta
        .map(|m| m.observed_route.clone())
        .unwrap_or(ObservedRoute::Unknown);

    validate_stream_identity(stream, stream_meta, req, &observed_route)?;
    let (target_device, target_meta) = validate_target_device(snapshot, req, &observed_route)?;

    if observed_route.direct_device_id() == Some(target_device.id) {
        return Ok(ValidatedMovePlan::AlreadyAtTarget { observed_route });
    }

    validate_expected_route(req.expected_device, &observed_route)?;

    let target_property_value = target_meta
        .and_then(|m| m.object_serial)
        .map(|serial| serial.to_string())
        .unwrap_or_else(|| target_device.name.clone());
    if target_property_value.trim().is_empty() {
        return Err((
            AudioMoveErrorCode::DeviceNotFound,
            format!(
                "Target device `{}` has no routable identifier",
                target_device.description
            ),
            observed_route,
        ));
    }

    Ok(ValidatedMovePlan::Dispatch {
        stream_id: stream.id,
        target_property_value,
        observed_route,
    })
}

fn check_generation(
    current_gen: u64,
    req: &AudioMoveRequest,
) -> Result<(), (AudioMoveErrorCode, String, ObservedRoute)> {
    let gens = [
        Some(req.stream.generation),
        Some(req.target_device.generation),
        req.expected_device.map(|exp| exp.generation),
    ];
    if gens.into_iter().flatten().all(|g| g == current_gen) {
        return Ok(());
    }
    Err((
        AudioMoveErrorCode::StaleGeneration,
        "Audio service restarted; refresh and try moving the stream again".to_owned(),
        ObservedRoute::Unknown,
    ))
}

fn validate_stream_identity(
    stream: &AudioStream,
    meta: Option<&AudioStreamRouting>,
    req: &AudioMoveRequest,
    observed_route: &ObservedRoute,
) -> Result<(), (AudioMoveErrorCode, String, ObservedRoute)> {
    if stream.direction != req.direction {
        return Err((
            AudioMoveErrorCode::DirectionMismatch,
            "Stream direction does not match move request".to_owned(),
            observed_route.clone(),
        ));
    }
    if let (Some(req_serial), Some(actual_serial)) =
        (req.stream.object_serial, meta.and_then(|m| m.object_serial))
        && req_serial != actual_serial
    {
        return Err((
            AudioMoveErrorCode::SerialMismatch,
            "Audio stream was replaced before the move could run".to_owned(),
            observed_route.clone(),
        ));
    }
    if let Some(reason) = meta.and_then(|m| m.immovable_reason.as_deref()) {
        return Err((
            AudioMoveErrorCode::StreamImmovable,
            reason.to_owned(),
            observed_route.clone(),
        ));
    }
    if observed_route.is_read_only() {
        let reason = match observed_route {
            ObservedRoute::Multiple { .. } => {
                "Stream is routed to multiple destinations and cannot be moved directly"
            }
            ObservedRoute::External { target_name, .. } => {
                return Err((
                    AudioMoveErrorCode::StreamImmovable,
                    format!("Stream is managed by `{target_name}` and kept read-only"),
                    observed_route.clone(),
                ));
            }
            _ => "Stream route is unknown; refresh before moving",
        };
        return Err((
            AudioMoveErrorCode::StreamImmovable,
            reason.to_owned(),
            observed_route.clone(),
        ));
    }
    Ok(())
}

fn validate_target_device<'a>(
    snapshot: &'a PipeWireSnapshot,
    req: &AudioMoveRequest,
    observed_route: &ObservedRoute,
) -> Result<
    (&'a AudioDevice, Option<&'a AudioDeviceIdentity>),
    (AudioMoveErrorCode, String, ObservedRoute),
> {
    let compatible = match req.direction {
        AudioStreamDirection::Playback => &snapshot.sinks,
        AudioStreamDirection::Record => &snapshot.sources,
    };
    let opposite = match req.direction {
        AudioStreamDirection::Playback => &snapshot.sources,
        AudioStreamDirection::Record => &snapshot.sinks,
    };
    let Some(device) = compatible
        .iter()
        .find(|d| d.id == req.target_device.node_id)
    else {
        if opposite.iter().any(|d| d.id == req.target_device.node_id) {
            return Err((
                AudioMoveErrorCode::DirectionMismatch,
                "Selected device does not match stream direction".to_owned(),
                observed_route.clone(),
            ));
        }
        return Err((
            AudioMoveErrorCode::DeviceNotFound,
            "Target audio device is no longer available".to_owned(),
            observed_route.clone(),
        ));
    };
    let meta = snapshot.routing.device_meta.get(&device.id);
    if let (Some(req_serial), Some(actual_serial)) = (
        req.target_device.object_serial,
        meta.and_then(|m| m.object_serial),
    ) && req_serial != actual_serial
    {
        return Err((
            AudioMoveErrorCode::SerialMismatch,
            format!(
                "Device `{}` was recreated; refresh and try again",
                device.description
            ),
            observed_route.clone(),
        ));
    }
    Ok((device, meta))
}

fn serials_compatible(expected: Option<u64>, actual: Option<u64>) -> bool {
    match (expected, actual) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

fn validate_expected_route(
    expected: Option<AudioObjectHandle>,
    observed: &ObservedRoute,
) -> Result<(), (AudioMoveErrorCode, String, ObservedRoute)> {
    let matches = match (expected, observed) {
        (None, ObservedRoute::Unlinked) => true,
        (
            Some(exp),
            ObservedRoute::Direct {
                device_id,
                device_serial,
            },
        ) => exp.node_id == *device_id && serials_compatible(exp.object_serial, *device_serial),
        _ => false,
    };
    if matches {
        return Ok(());
    }
    Err((
        AudioMoveErrorCode::ExpectedRouteMismatch,
        "Stream route changed before this move could run".to_owned(),
        observed.clone(),
    ))
}

fn route_includes_device(route: &ObservedRoute, device_id: u32) -> bool {
    match route {
        ObservedRoute::Direct {
            device_id: linked_id,
            ..
        } => *linked_id == device_id,
        ObservedRoute::Multiple { device_ids } => device_ids.contains(&device_id),
        ObservedRoute::Unlinked | ObservedRoute::External { .. } | ObservedRoute::Unknown => false,
    }
}

fn stream_app_label(stream: &AudioStream) -> Option<String> {
    let label = stream
        .app_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| stream.description.trim());
    (!label.is_empty()).then(|| label.to_owned())
}

#[must_use]
pub fn connected_apps_for_device(
    snapshot: &PipeWireSnapshot,
    device_id: u32,
    direction: AudioStreamDirection,
) -> Vec<String> {
    let apps: BTreeSet<String> = snapshot
        .streams
        .iter()
        .filter(|stream| stream.direction == direction)
        .filter(|stream| {
            snapshot
                .routing
                .stream_meta
                .get(&stream.id)
                .is_some_and(|meta| route_includes_device(&meta.observed_route, device_id))
        })
        .filter_map(stream_app_label)
        .collect();
    apps.into_iter().collect()
}

impl PipeWireSnapshot {
    #[must_use]
    pub fn stream_route(&self, stream_id: u32) -> ObservedRoute {
        self.routing
            .stream_meta
            .get(&stream_id)
            .map(|m| m.observed_route.clone())
            .unwrap_or(ObservedRoute::Unknown)
    }

    #[must_use]
    pub fn stream_handle(&self, stream_id: u32) -> Option<AudioObjectHandle> {
        let stream = self.streams.iter().find(|s| s.id == stream_id)?;
        let serial = self
            .routing
            .stream_meta
            .get(&stream.id)
            .and_then(|m| m.object_serial);
        Some(AudioObjectHandle {
            generation: self.routing.generation,
            node_id: stream.id,
            object_serial: serial,
        })
    }

    #[must_use]
    pub fn device_handle(&self, device_id: u32) -> Option<AudioObjectHandle> {
        let exists = self
            .sinks
            .iter()
            .chain(&self.sources)
            .any(|d| d.id == device_id);
        if !exists {
            return None;
        }
        let serial = self
            .routing
            .device_meta
            .get(&device_id)
            .and_then(|m| m.object_serial);
        Some(AudioObjectHandle {
            generation: self.routing.generation,
            node_id: device_id,
            object_serial: serial,
        })
    }

    #[must_use]
    pub fn connected_apps_for_device(
        &self,
        device_id: u32,
        direction: AudioStreamDirection,
    ) -> Vec<String> {
        connected_apps_for_device(self, device_id, direction)
    }
}
