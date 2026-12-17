// SPDX-License-Identifier: MIT

//! PipeWire default devices and node or stream volume and mute controls.

use kylver_luau::{HostError, HostResult, ServiceDomain};
use kylver_services::{ServiceHub, ShellSnapshot};
use serde_json::Value;

use super::arguments::{extract_bool_at, extract_f64_at, extract_u64, extract_u64_at};
use super::{RealHostBridge, serialize_json, service_err_to_host, snapshot_domain_to_json};

#[derive(Clone, Copy)]
enum Target {
    Device,
    Stream,
}

fn device_id(snap: &ShellSnapshot, params: &Value, method: &str) -> HostResult<u32> {
    extract_u64(params, &["id", "node_id"])
        .and_then(|v| u32::try_from(v).ok())
        .or_else(|| snap.pipewire.default_sink().map(|d| d.id))
        .ok_or_else(|| HostError::InvalidArgument(format!("pipewire.{method} requires node id")))
}

fn stream_id(params: &Value, method: &str) -> HostResult<u32> {
    extract_u64_at(params, &["id", "stream_id", "node_id"], 0)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| HostError::InvalidArgument(format!("pipewire.{method} requires stream id")))
}

fn volume(params: &Value, index: usize, method: &str) -> HostResult<f64> {
    extract_f64_at(params, &["volume", "value"], index)
        .ok_or_else(|| HostError::InvalidArgument(format!("pipewire.{method} requires volume")))
}

fn muted(params: &Value, index: usize, method: &str) -> HostResult<bool> {
    extract_bool_at(params, &["muted", "value"], index)
        .ok_or_else(|| HostError::InvalidArgument(format!("pipewire.{method} requires muted bool")))
}

impl RealHostBridge {
    pub(super) fn handle_pipewire_call(&self, method: &str, params: Value) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        match method {
            "snapshot" | "status" | "read" | "state" | "audio_status" => {
                snapshot_domain_to_json(&snap, ServiceDomain::PipeWire)
            }
            "nodes" => serialize_json(&snap.pipewire.nodes),
            "sinks" => serialize_json(&snap.pipewire.sinks),
            "sources" => serialize_json(&snap.pipewire.sources),
            "streams" => serialize_json(&snap.pipewire.streams),
            "peak_level" => serialize_json(&snap.pipewire.mic_peak),

            "set_default_sink" | "set_default_source" => self.set_default_device(method, &params),
            "set_volume" => {
                // A single number (bare or wrapped) is a volume, never a node ID.
                let (node, index) = match &params {
                    Value::Array(arr) if arr.len() >= 2 => (&params, 1),
                    Value::Array(_) | Value::Number(_) => (&Value::Null, 0),
                    _ => (&params, 0),
                };
                let id = device_id(&snap, node, method)?;
                self.set_volume(Target::Device, id, volume(&params, index, method)?)
            }
            "set_muted" => {
                let index = usize::from(params.as_array().is_some_and(|arr| arr.len() >= 2));
                let id = device_id(&snap, &params, method)?;
                self.set_muted(Target::Device, id, muted(&params, index, method)?)
            }
            "toggle_mute" => self.toggle_mute(device_id(&snap, &params, method)?),
            "set_stream_volume" => self.set_volume(
                Target::Stream,
                stream_id(&params, method)?,
                volume(&params, 1, method)?,
            ),
            "set_stream_muted" => self.set_muted(
                Target::Stream,
                stream_id(&params, method)?,
                muted(&params, 1, method)?,
            ),

            other => Err(HostError::Unsupported(format!("service.pipewire.{other}"))),
        }
    }

    fn set_default_device(&self, method: &str, params: &Value) -> HostResult<Value> {
        let id = extract_u64(params, &["id", "node_id"])
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| HostError::InvalidArgument(format!("pipewire.{method} requires id")))?;
        let sink = method == "set_default_sink";
        if self.offline_io_sandbox {
            let mut next = self.hub.pipewire().snapshot();
            let devices = if sink {
                next.default_sink_id = Some(id);
                &mut next.sinks
            } else {
                next.default_source_id = Some(id);
                &mut next.sources
            };
            for device in devices {
                device.is_default = device.id == id;
            }
            self.hub.pipewire().set_snapshot(next.clone());
            self.hub.sync_service_snapshots();
            return serialize_json(&next);
        }
        let next = if sink {
            self.try_block_on(self.hub.pipewire().set_default_sink(id))?
        } else {
            self.try_block_on(self.hub.pipewire().set_default_source(id))?
        }
        .map_err(service_err_to_host)?;
        self.hub.sync_service_snapshots();
        serialize_json(&next)
    }

    fn set_volume(&self, target: Target, id: u32, volume: f64) -> HostResult<Value> {
        if self.offline_io_sandbox {
            let next = apply_offline_pipewire_volume(&self.hub, id, volume);
            return serialize_json(&next);
        }
        if self.hub.pipewire().is_live() {
            let next =
                self.hub
                    .pipewire()
                    .set_volume_optimistic(&self.hub.runtime_handle(), id, volume);
            self.hub.sync_service_snapshots();
            return serialize_json(&next);
        }

        let next = match target {
            Target::Device => self.try_block_on(self.hub.pipewire().set_volume(id, volume))?,
            Target::Stream => {
                self.try_block_on(self.hub.pipewire().set_stream_volume(id, volume))?
            }
        }
        .map_err(service_err_to_host)?;

        self.hub.sync_service_snapshots();
        serialize_json(&next)
    }

    fn set_muted(&self, target: Target, id: u32, muted: bool) -> HostResult<Value> {
        if self.offline_io_sandbox {
            let next = apply_offline_pipewire_muted(&self.hub, id, Some(muted));
            return serialize_json(&next);
        }

        let next = match target {
            Target::Device => self.try_block_on(self.hub.pipewire().set_muted(id, muted))?,
            Target::Stream => self.try_block_on(self.hub.pipewire().set_stream_muted(id, muted))?,
        }
        .map_err(service_err_to_host)?;

        self.hub.sync_service_snapshots();
        serialize_json(&next)
    }

    fn toggle_mute(&self, id: u32) -> HostResult<Value> {
        if self.offline_io_sandbox {
            let next = apply_offline_pipewire_muted(&self.hub, id, None);
            return serialize_json(&next);
        }
        let next = self
            .try_block_on(self.hub.pipewire().toggle_mute(id))?
            .map_err(service_err_to_host)?;
        self.hub.sync_service_snapshots();
        serialize_json(&next)
    }
}

fn apply_offline_pipewire_volume(
    hub: &ServiceHub,
    node_id: u32,
    volume: f64,
) -> kylver_services::pipewire::PipeWireSnapshot {
    let clamped = kylver_services::pipewire::clamp_volume(volume);
    let pct = kylver_services::pipewire::volume_to_percent(clamped);
    let mut next = hub.pipewire().snapshot();

    for device in next
        .sinks
        .iter_mut()
        .chain(&mut next.sources)
        .filter(|d| d.id == node_id)
    {
        device.volume = clamped;
        device.volume_pct = pct;
    }
    for stream in next.streams.iter_mut().filter(|s| s.id == node_id) {
        stream.volume = clamped;
        stream.volume_pct = pct;
    }

    hub.pipewire().set_snapshot(next.clone());
    hub.sync_service_snapshots();
    next
}

fn apply_offline_pipewire_muted(
    hub: &ServiceHub,
    node_id: u32,
    explicit: Option<bool>,
) -> kylver_services::pipewire::PipeWireSnapshot {
    let mut next = hub.pipewire().snapshot();

    for device in next
        .sinks
        .iter_mut()
        .chain(&mut next.sources)
        .filter(|d| d.id == node_id)
    {
        device.muted = explicit.unwrap_or(!device.muted);
    }
    for stream in next.streams.iter_mut().filter(|s| s.id == node_id) {
        stream.muted = explicit.unwrap_or(!stream.muted);
    }

    hub.pipewire().set_snapshot(next.clone());
    hub.sync_service_snapshots();
    next
}
