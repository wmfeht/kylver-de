// SPDX-License-Identifier: MIT

use serde_json::{Value, json};

use super::{MockHostState, extract_id_param};

impl MockHostState {
    pub(super) fn media(&mut self, method: &str, params: &Value) -> Value {
        match method {
            "players" => Value::Array(self.media_players.clone()),
            "active" | "refresh_position" => self.media_active_player(),
            "select" => {
                if let Some(key) = extract_id_param(params, &["key"])
                    && self
                        .media_players
                        .iter()
                        .any(|p| p.get("key").and_then(Value::as_str) == Some(key.as_str()))
                {
                    self.media_active_key = key;
                }
                self.media_active_player()
            }
            "play_pause" => self.update_player(toggle_playback),
            "play" => self.update_player(|p| p["playback_status"] = json!("Playing")),
            "pause" => self.update_player(|p| p["playback_status"] = json!("Paused")),
            "next" | "previous" => self.update_player(|p| {
                p["title"] = json!(if method == "next" { "Wait" } else { "Intro" });
                p["position_us"] = json!(0_u64);
            }),
            "seek" => self.update_player(|p| seek(p, params)),
            "set_position" => self.update_player(|p| {
                let target = params
                    .get("position_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                p["position_us"] = json!(target.min(track_length(p)));
            }),
            _ => super::ok(),
        }
    }

    fn update_player(&mut self, update: impl FnOnce(&mut Value)) -> Value {
        if let Some(player) = self
            .media_players
            .iter_mut()
            .find(|p| p.get("key").and_then(Value::as_str) == Some(self.media_active_key.as_str()))
        {
            update(player);
        }
        self.media_snapshot()
    }

    fn media_active_player(&self) -> Value {
        self.media_players
            .iter()
            .find(|p| p.get("key").and_then(Value::as_str) == Some(self.media_active_key.as_str()))
            .or_else(|| self.media_players.first())
            .cloned()
            .unwrap_or(Value::Null)
    }

    pub(crate) fn media_snapshot(&self) -> Value {
        let active = self.media_active_player();
        json!({
            "available": true,
            "active_key": if active.is_null() { Value::Null } else { Value::String(self.media_active_key.clone()) },
            "active": active,
            "players": self.media_players
        })
    }
}

fn toggle_playback(player: &mut Value) {
    let playing = player
        .get("playback_status")
        .and_then(Value::as_str)
        .is_some_and(|st| st.eq_ignore_ascii_case("playing"));
    player["playback_status"] = json!(if playing { "Paused" } else { "Playing" });
}

fn track_length(player: &Value) -> u64 {
    player
        .get("length_us")
        .and_then(Value::as_u64)
        .unwrap_or(u64::MAX)
}

fn seek(player: &mut Value, params: &Value) {
    let offset_us = params.get("offset_us").and_then(Value::as_i64).unwrap_or(0);
    let cur = player
        .get("position_us")
        .and_then(Value::as_u64)
        .unwrap_or(0) as i64;
    let next = (cur + offset_us).clamp(0, track_length(player) as i64) as u64;
    player["position_us"] = json!(next);
}
