// SPDX-License-Identifier: MIT

use calloop::channel::Sender;
use kylver_services::{AudioMoveRequest, RememberRouteRequest, SavedAudioRoute, ServiceHub};
use serde::de::DeserializeOwned;

use super::super::commands::encode_shell_command_reply;
use super::super::transport::HostTransport;
use super::super::{CommandResult, CommandRoute, DeferredShellReply, HostRuntime};

fn parse_json_arg<T: DeserializeOwned>(args: &[String], action: &str) -> Result<T, String> {
    let raw = args
        .first()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{action} requires a JSON request payload"))?;
    serde_json::from_str::<T>(raw).map_err(|err| format!("invalid {action} payload: {err}"))
}

pub(super) fn resolve_test_sound_target(
    hub: &ServiceHub,
    args: &[String],
) -> Result<Option<(String, String)>, String> {
    let Some(raw_id) = args
        .first()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    let device_id = raw_id.parse::<u32>().map_err(|_| {
        format!("audio-test-sound target must be a numeric sink id, got `{raw_id}`")
    })?;
    let snap = hub.pipewire().snapshot();
    let sink = snap
        .sinks
        .iter()
        .find(|s| s.id == device_id)
        .ok_or_else(|| format!("unknown output device `{device_id}`"))?;
    let pw_target = snap
        .routing
        .device_meta
        .get(&sink.id)
        .and_then(|m| m.object_serial)
        .map(|s| s.to_string())
        .unwrap_or_else(|| sink.name.clone());
    Ok(Some((pw_target, sink.name.clone())))
}

impl<T: HostTransport> HostRuntime<T> {
    pub(in crate::host) fn dispatch_deferred_audio_move(
        &self,
        route: CommandRoute<'_>,
        args: &[String],
    ) {
        let req = match parse_json_arg::<AudioMoveRequest>(args, "audio-move-stream") {
            Ok(req) => req,
            Err(err) => {
                self.finish_shell_command_reply(route, Err(err));
                return;
            }
        };
        let Some(reply_tx) = self.sync_reply_tx.clone() else {
            return;
        };
        spawn_deferred_audio_move(&self.hub, reply_tx, route.seq, req);
    }

    pub(super) fn handle_audio_move_sync(&self, args: &[String]) -> CommandResult {
        let req: AudioMoveRequest = parse_json_arg(args, "audio-move-stream")?;
        let service = self.hub.pipewire().clone();
        let outcome = self.block_on_settings_future("audio-move-stream", async move {
            service.move_stream(&req).await
        })?;
        self.hub.sync_service_snapshots();
        serde_json::to_value(&outcome)
            .map_err(|err| format!("failed to serialize audio move outcome: {err}"))
    }

    pub(super) fn handle_audio_remember_route(&self, args: &[String]) -> CommandResult {
        let req: RememberRouteRequest = parse_json_arg(args, "audio-set-remember-route")?;
        self.finish_saved_routes_update(
            self.hub
                .pipewire()
                .apply_remember_routes(&req)
                .map_err(|err| err.to_string()),
        )
    }

    pub(super) fn handle_audio_forget_device_routes(&self, args: &[String]) -> CommandResult {
        let key = args
            .first()
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "audio-forget-device-routes requires a device key".to_owned())?;
        self.finish_saved_routes_update(
            self.hub
                .pipewire()
                .forget_device_routes(key)
                .map_err(|err| err.to_string()),
        )
    }

    fn finish_saved_routes_update(
        &self,
        result: Result<Vec<SavedAudioRoute>, String>,
    ) -> CommandResult {
        let saved = result?;
        self.hub.sync_service_snapshots();
        Ok(serde_json::json!({
            "ok": true,
            "saved_routes": saved,
        }))
    }
}

fn spawn_deferred_audio_move(
    hub: &ServiceHub,
    reply_tx: Sender<DeferredShellReply>,
    seq: u32,
    req: AudioMoveRequest,
) {
    let hub_clone = hub.clone();
    let rt = hub.runtime_handle();
    rt.spawn(async move {
        let outcome = hub_clone.pipewire().move_stream(&req).await;
        hub_clone.sync_service_snapshots();
        if seq == 0 {
            return;
        }
        let result = serde_json::to_value(&outcome)
            .map_err(|err| format!("failed to serialize audio move outcome: {err}"));
        let (ok, payload) = encode_shell_command_reply(result);
        if reply_tx
            .send(DeferredShellReply { seq, ok, payload })
            .is_err()
        {
            tracing::debug!(
                target: super::super::LOG_TARGET,
                seq,
                "dropping deferred audio-move-stream shell_reply because shell event loop shut down"
            );
        }
    });
}
