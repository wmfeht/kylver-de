// SPDX-License-Identifier: MIT

use super::*;

#[derive(Debug, Clone)]
pub(super) struct MockPlayer {
    pub(super) key: String,
    pub(super) bus_name: String,
    pub(super) identity: String,
    pub(super) playback_status: String,
    pub(super) title: String,
    pub(super) artist: String,
    album: String,
    pub(super) art_url: Option<String>,
    track_id: Option<String>,
    pub(super) length_us: Option<u64>,
    pub(super) position_us: Option<u64>,
    position_updated_at_ms: Option<u64>,
    can_play: bool,
    pub(super) can_pause: bool,
    pub(super) can_go_next: bool,
    pub(super) can_go_previous: bool,
    pub(super) can_seek: bool,
    can_control: bool,
}

impl MockPlayer {
    pub(super) fn spotify_playing(now_ms: u64) -> Self {
        Self {
            key: "spotify".to_owned(),
            bus_name: "org.mpris.MediaPlayer2.spotify".to_owned(),
            identity: "Spotify".to_owned(),
            playback_status: "playing".to_owned(),
            title: "Midnight City".to_owned(),
            artist: "M83".to_owned(),
            album: "Hurry Up, We're Dreaming".to_owned(),
            art_url: Some("file:///tmp/my%20album.jpg".to_owned()),
            track_id: Some("/org/mpris/MediaPlayer2/Track/1".to_owned()),
            length_us: Some(243_000_000),
            position_us: Some(65_000_000),
            position_updated_at_ms: Some(now_ms),
            can_play: true,
            can_pause: true,
            can_go_next: true,
            can_go_previous: true,
            can_seek: true,
            can_control: true,
        }
    }

    pub(super) fn mpv_paused() -> Self {
        Self {
            key: "mpv".to_owned(),
            bus_name: "org.mpris.MediaPlayer2.mpv".to_owned(),
            identity: "mpv".to_owned(),
            playback_status: "paused".to_owned(),
            title: "Symphony No. 9".to_owned(),
            artist: "Beethoven".to_owned(),
            album: "Complete Works".to_owned(),
            art_url: None,
            track_id: Some("/org/mpris/MediaPlayer2/Track/2".to_owned()),
            length_us: Some(7_200_000_000),
            position_us: Some(3_665_000_000),
            position_updated_at_ms: None,
            can_play: true,
            can_pause: true,
            can_go_next: true,
            can_go_previous: true,
            can_seek: true,
            can_control: true,
        }
    }

    fn update_position(&mut self, requested: u64) -> u64 {
        let position = self.length_us.map_or(requested, |len| requested.min(len));
        self.position_us = Some(position);
        self.position_updated_at_ms = Some(now_epoch_ms());
        position
    }

    fn to_json(&self) -> Value {
        let mut obj = json!({
            "key": self.key,
            "bus_name": self.bus_name,
            "identity": self.identity,
            "playback_status": self.playback_status,
            "title": self.title,
            "artist": self.artist,
            "album": self.album,
            "can_play": self.can_play,
            "can_pause": self.can_pause,
            "can_go_next": self.can_go_next,
            "can_go_previous": self.can_go_previous,
            "can_seek": self.can_seek,
            "can_control": self.can_control,
            "is_proxy": false,
            "has_active_audio_stream": self.playback_status == "playing",
        });
        if let Some(map) = obj.as_object_mut() {
            if let Some(art) = &self.art_url {
                map.insert("art_url".to_owned(), Value::String(art.clone()));
            }
            if let Some(tid) = &self.track_id {
                map.insert("track_id".to_owned(), Value::String(tid.clone()));
            }
            if let Some(len) = self.length_us {
                map.insert("length_us".to_owned(), json!(len));
            }
            if let Some(pos) = self.position_us {
                map.insert("position_us".to_owned(), json!(pos));
            }
            if let Some(ts) = self.position_updated_at_ms {
                map.insert("position_updated_at_ms".to_owned(), json!(ts));
            }
        }
        obj
    }
}

#[derive(Debug)]
pub(super) struct MediaMockState {
    pub(super) players: Vec<MockPlayer>,
    pub(super) active_key: Option<String>,
    pub(super) config: Value,
    pub(super) panel_visible: bool,
    pub(super) fail_ui_panel: bool,
    pub(super) refresh_position_ok: bool,
    pub(super) calls: Vec<(ServiceDomain, String, Value)>,
    ui_commands: Vec<UiCommand>,
    pub(super) ipc_targets: Vec<String>,
}

impl Default for MediaMockState {
    fn default() -> Self {
        Self {
            players: Vec::new(),
            active_key: None,
            config: json!({}),
            panel_visible: false,
            fail_ui_panel: false,
            refresh_position_ok: true,
            calls: Vec::new(),
            ui_commands: Vec::new(),
            ipc_targets: Vec::new(),
        }
    }
}

impl MediaMockState {
    fn player_index(&self, key: &str) -> Option<usize> {
        self.players
            .iter()
            .position(|p| p.key == key || p.bus_name == key)
    }

    fn active_index(&self) -> usize {
        self.active_key
            .as_deref()
            .and_then(|key| self.player_index(key))
            .unwrap_or(0)
    }

    fn active_player(&self) -> Option<&MockPlayer> {
        self.players.get(self.active_index())
    }

    fn active_player_mut(&mut self) -> Option<&mut MockPlayer> {
        let index = self.active_index();
        self.players.get_mut(index)
    }

    fn select(&mut self, params: &Value) -> HostResult<Value> {
        let key = params
            .as_str()
            .or_else(|| params.get("key").and_then(Value::as_str))
            .ok_or_else(|| {
                HostError::InvalidArgument("media.select requires player key".to_owned())
            })?;
        let index = self
            .player_index(key)
            .ok_or_else(|| HostError::OperationFailed(format!("unknown player '{key}'")))?;
        self.active_key = Some(self.players[index].key.clone());
        Ok(self.snapshot())
    }

    fn set_position(&mut self, params: &Value) -> HostResult<Value> {
        let pos = params
            .get("position_us")
            .and_then(Value::as_i64)
            .ok_or_else(|| {
                HostError::InvalidArgument("set_position requires position_us".to_owned())
            })?;
        let pos = u64::try_from(pos).map_err(|_| {
            HostError::InvalidArgument("position_us must be non-negative".to_owned())
        })?;
        if let Some(player) = self.active_player_mut() {
            player.update_position(pos);
        }
        Ok(json!({ "ok": true, "position_us": pos }))
    }

    fn seek(&mut self, params: &Value) -> HostResult<Value> {
        let offset = params
            .get("offset_us")
            .and_then(Value::as_i64)
            .ok_or_else(|| HostError::InvalidArgument("seek requires offset_us".to_owned()))?;
        let next_pos = self.active_player_mut().map_or(0, |player| {
            let cur = player.position_us.unwrap_or(0);
            player.update_position(cur.saturating_add_signed(offset))
        });
        Ok(json!({ "ok": true, "offset_us": offset, "position_us": next_pos }))
    }

    fn refresh_position(&self) -> Value {
        if !self.refresh_position_ok {
            return json!({ "ok": false, "position_us": 199_000_000_u64 });
        }
        let pos = self.active_player().and_then(|p| p.position_us);
        json!({ "ok": true, "position_us": pos })
    }

    pub(super) fn ui_command(&mut self, ext_id: &str, command: UiCommand) -> HostResult<Value> {
        self.ui_commands.push(command.clone());
        match command {
            UiCommand::TogglePanel { panel_id, .. }
            | UiCommand::TogglePopup {
                popup_id: panel_id, ..
            } => {
                if self.fail_ui_panel {
                    return Err(HostError::OperationFailed(
                        "mock toggle_panel failed".to_owned(),
                    ));
                }
                let owner = panel_id
                    .filter(|id| !id.trim().is_empty())
                    .unwrap_or_else(|| ext_id.to_owned());
                self.panel_visible = !self.panel_visible;
                Ok(json!({
                    "panel_id": owner,
                    "visible": self.panel_visible,
                }))
            }
            UiCommand::OpenPanel { panel_id, .. }
            | UiCommand::OpenPopup {
                popup_id: panel_id, ..
            } => {
                if self.fail_ui_panel {
                    return Err(HostError::OperationFailed(
                        "mock open_panel failed".to_owned(),
                    ));
                }
                let owner = panel_id
                    .filter(|id| !id.trim().is_empty())
                    .unwrap_or_else(|| ext_id.to_owned());
                self.panel_visible = true;
                Ok(json!({
                    "panel_id": owner,
                    "visible": true,
                }))
            }
            UiCommand::ClosePanel { .. } | UiCommand::ClosePopup { .. } => {
                let closed = self.panel_visible;
                self.panel_visible = false;
                Ok(json!({ "closed": closed }))
            }
            _ => Ok(json!({ "ok": true })),
        }
    }

    pub(super) fn media_call(&mut self, method: &str, params: &Value) -> HostResult<Value> {
        match method {
            "snapshot" | "status" | "read" => Ok(self.snapshot()),
            "players" => Ok(Value::Array(
                self.players.iter().map(MockPlayer::to_json).collect(),
            )),
            "active" => Ok(self
                .active_player()
                .map_or(Value::Null, MockPlayer::to_json)),
            "select" => self.select(params),
            "play_pause" => {
                if let Some(p) = self.active_player_mut() {
                    p.playback_status = if p.playback_status == "playing" {
                        "paused".to_owned()
                    } else {
                        "playing".to_owned()
                    };
                }
                Ok(json!({ "ok": true }))
            }
            "play" => {
                if let Some(p) = self.active_player_mut() {
                    p.playback_status = "playing".to_owned();
                }
                Ok(json!({ "ok": true }))
            }
            "pause" => {
                if let Some(p) = self.active_player_mut() {
                    p.playback_status = "paused".to_owned();
                }
                Ok(json!({ "ok": true }))
            }
            "next" | "previous" => Ok(json!({ "ok": true })),
            "set_position" => self.set_position(params),
            "seek" => self.seek(params),
            "refresh_position" => Ok(self.refresh_position()),
            other => Err(HostError::Unsupported(format!("media.{other}"))),
        }
    }

    fn snapshot(&self) -> Value {
        let active = self.active_player().map(MockPlayer::to_json);
        let active_key = self.active_player().map(|p| p.key.clone());
        json!({
            "available": true,
            "active_key": active_key,
            "active": active,
            "players": self.players.iter().map(MockPlayer::to_json).collect::<Vec<_>>(),
        })
    }
}

#[derive(Default)]
pub(super) struct MediaMockBridge {
    state: Mutex<MediaMockState>,
}

impl MediaMockBridge {
    pub(super) fn lock_state(&self) -> MutexGuard<'_, MediaMockState> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    pub(super) fn snapshot(&self) -> Value {
        self.lock_state().snapshot()
    }

    pub(super) fn clear_calls(&self) {
        let mut s = self.lock_state();
        s.calls.clear();
        s.ui_commands.clear();
    }

    pub(super) fn media_calls(&self) -> Vec<(String, Value)> {
        self.lock_state()
            .calls
            .iter()
            .filter(|(domain, _, _)| *domain == ServiceDomain::Media)
            .map(|(_, method, params)| (method.clone(), params.clone()))
            .collect()
    }

    pub(super) fn count_media_call(&self, method: &str) -> usize {
        self.media_calls()
            .iter()
            .filter(|(m, _)| m == method)
            .count()
    }
}
