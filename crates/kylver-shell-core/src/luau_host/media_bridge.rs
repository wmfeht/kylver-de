// SPDX-License-Identifier: MIT

//! Playback control, seeking and position reporting.

use std::future::Future;
use std::time::{SystemTime, UNIX_EPOCH};

use kylver_luau::{HostError, HostResult, ServiceDomain};
use kylver_services::ServiceError;
use serde_json::{Value, json};

use super::arguments::{extract_str, parse_json_strict_i64};
use super::{
    FAST_BRIDGE_OP_TIMEOUT, RealHostBridge, serialize_json, service_err_to_host,
    snapshot_domain_to_json,
};

impl RealHostBridge {
    pub(super) fn handle_media_call(&self, method: &str, params: Value) -> HostResult<Value> {
        let snap = self.hub.snapshot();
        match method {
            "snapshot" | "status" | "read" => snapshot_domain_to_json(&snap, ServiceDomain::Media),
            "players" => serialize_json(&snap.media.players),
            "active" => serialize_json(&snap.media.active),
            "select" => {
                let key =
                    extract_str(&params, &["key", "bus_name", "name", "id"]).ok_or_else(|| {
                        HostError::InvalidArgument("media.select requires player key".to_owned())
                    })?;
                let next = self
                    .hub
                    .media()
                    .select_player(key)
                    .map_err(service_err_to_host)?;
                self.hub.sync_service_snapshots();
                serialize_json(&next)
            }
            "play_pause" => {
                self.try_block_on(self.hub.media().play_pause())?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "play" => {
                self.try_block_on(self.hub.media().play())?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "pause" => {
                self.try_block_on(self.hub.media().pause())?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "next" => {
                self.try_block_on(self.hub.media().next())?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "previous" => {
                self.try_block_on(self.hub.media().previous())?
                    .map_err(service_err_to_host)?;
                Ok(json!({ "ok": true }))
            }
            "seek" => self.media_seek(&params),
            "set_position" => self.media_set_position(&params),
            "refresh_position" => self.refresh_position(),
            other => Err(HostError::Unsupported(format!("service.media.{other}"))),
        }
    }

    fn offline_seek(
        &self,
        position: impl FnOnce(&kylver_services::media::MprisPlayer) -> u64,
    ) -> HostResult<u64> {
        let active = self
            .hub
            .media()
            .snapshot()
            .active
            .ok_or_else(|| HostError::OperationFailed("no active MPRIS player".to_owned()))?;
        if !active.can_seek {
            return Err(HostError::InvalidArgument(format!(
                "active MPRIS player `{}` does not support seeking",
                active.key
            )));
        }
        let next_pos = position(&active);
        let now_ms = now_unix_epoch_ms();
        let next_i64 = i64::try_from(next_pos).unwrap_or(i64::MAX);
        let _ = self
            .hub
            .media()
            .apply_seeked_signal(&active.bus_name, next_i64, now_ms);
        self.hub.sync_service_snapshots();
        Ok(next_pos)
    }

    fn live_seek(
        &self,
        operation: &str,
        seek: impl Future<Output = Result<(), ServiceError>> + Send,
    ) -> HostResult<Option<u64>> {
        self.try_block_on_timeout(FAST_BRIDGE_OP_TIMEOUT, operation, seek)?
            .map_err(service_err_to_host)?;
        self.hub.sync_service_snapshots();
        Ok(self
            .hub
            .media()
            .snapshot()
            .active
            .and_then(|p| p.position_us))
    }

    fn media_seek(&self, params: &Value) -> HostResult<Value> {
        let offset_us = parse_media_seek_offset_json(params)?;
        if self.offline_io_sandbox {
            let next_pos = self.offline_seek(|active| {
                kylver_services::media::apply_relative_seek_us(
                    active.position_us,
                    offset_us,
                    active.length_us,
                )
            })?;
            return Ok(json!({
                "ok": true,
                "offset_us": offset_us,
                "position_us": next_pos,
            }));
        }
        let pos = self.live_seek("media.seek", self.hub.media().seek(offset_us))?;
        Ok(json!({
            "ok": true,
            "offset_us": offset_us,
            "position_us": pos,
        }))
    }

    fn media_set_position(&self, params: &Value) -> HostResult<Value> {
        let position_us = parse_media_position_json(params)?;
        if self.offline_io_sandbox {
            let clamped = self.offline_seek(|active| {
                kylver_services::media::clamp_position_us(position_us, active.length_us)
            })?;
            return Ok(json!({
                "ok": true,
                "position_us": clamped,
            }));
        }
        let pos = self.live_seek(
            "media.set_position",
            self.hub.media().set_position(position_us),
        )?;
        Ok(json!({
            "ok": true,
            "position_us": pos,
        }))
    }

    fn refresh_position(&self) -> HostResult<Value> {
        let pos = self
            .try_block_on_timeout(
                FAST_BRIDGE_OP_TIMEOUT,
                "media.refresh_position",
                self.hub.media().refresh_position(),
            )?
            .map_err(service_err_to_host)?;
        self.hub.sync_service_snapshots();
        Ok(json!({
            "ok": true,
            "position_us": pos,
        }))
    }
}

fn now_unix_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

fn parse_media_seek_offset_json(params: &Value) -> HostResult<i64> {
    let raw = match params {
        Value::Object(map) => ["offset_us", "offset", "delta_us", "delta"]
            .iter()
            .find_map(|k| map.get(*k))
            .ok_or_else(|| {
                HostError::InvalidArgument("media.seek requires finite `offset_us`".to_owned())
            })?,
        Value::Array(arr) => arr.first().ok_or_else(|| {
            HostError::InvalidArgument("media.seek requires finite `offset_us`".to_owned())
        })?,
        Value::Null => {
            return Err(HostError::InvalidArgument(
                "media.seek requires finite `offset_us`".to_owned(),
            ));
        }
        other => other,
    };
    parse_json_strict_i64(raw, "media.seek offset_us")
}

fn parse_media_position_json(params: &Value) -> HostResult<i64> {
    let raw = match params {
        Value::Object(map) => ["position_us", "position"]
            .iter()
            .find_map(|k| map.get(*k))
            .ok_or_else(|| {
                HostError::InvalidArgument(
                    "media.set_position requires non-negative finite `position_us`".to_owned(),
                )
            })?,
        Value::Array(arr) => arr.first().ok_or_else(|| {
            HostError::InvalidArgument(
                "media.set_position requires non-negative finite `position_us`".to_owned(),
            )
        })?,
        Value::Null => {
            return Err(HostError::InvalidArgument(
                "media.set_position requires non-negative finite `position_us`".to_owned(),
            ));
        }
        other => other,
    };
    let parsed = parse_json_strict_i64(raw, "media.set_position position_us")?;
    if parsed < 0 {
        return Err(HostError::InvalidArgument(format!(
            "media.set_position position_us must be non-negative, got {parsed}"
        )));
    }
    Ok(parsed)
}
