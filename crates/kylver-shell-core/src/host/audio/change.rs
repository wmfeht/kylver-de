// SPDX-License-Identifier: MIT

use kylver_services::pipewire::PipeWireChange as Change;
use kylver_services::pipewire::volume_to_percent;
use kylver_services::{PipeWireService, PipeWireSnapshot};

use super::{SettingsRequest, parse_bool_arg, parse_u32_arg, parse_volume_arg};

#[cfg(test)]
mod tests;

pub(in crate::host) const UNKNOWN_DEVICE_ERROR: &str = "unknown audio device";
pub(in crate::host) const NOT_DEFAULT_ERROR: &str = "audio device is no longer the default";

#[derive(Clone, Copy)]
pub(in crate::host) struct Edit {
    id: u32,
    change: Change,
    stream: bool,
    require_default: bool,
}

impl Edit {
    pub(in crate::host) const fn for_mute(id: u32, muted: bool, require_default: bool) -> Self {
        Self {
            id,
            change: Change::Muted(muted),
            stream: false,
            require_default,
        }
    }

    pub fn parse(request: SettingsRequest<'_>) -> Result<Self, String> {
        let SettingsRequest { action, args } = request;
        let id = parse_u32_arg(args.first(), &format!("{action} requires a node id"))?;
        let change = match action {
            "audio-set-default-sink" => Change::Default { sink: true },
            "audio-set-default-source" => Change::Default { sink: false },
            "audio-set-volume" | "audio-set-stream-volume" => {
                Change::Volume(parse_volume_arg(args.get(1), action)?)
            }
            "audio-set-muted" | "audio-set-stream-muted" => Change::Muted(
                parse_bool_arg(args.get(1).map(String::as_str))
                    .ok_or_else(|| format!("{action} requires [id, bool]"))?,
            ),
            _ => return Err(format!("unknown settings command `{action}`")),
        };
        let required = if matches!(change, Change::Default { .. }) {
            1
        } else {
            2
        };
        let require_default = match &args[required..] {
            [] => false,
            [flag] if flag == "require_default" => true,
            _ => return Err("expected optional require_default".into()),
        };
        Ok(Self {
            id,
            change,
            stream: action.starts_with("audio-set-stream-"),
            require_default,
        })
    }

    pub async fn deliver(self, service: &PipeWireService) -> Result<&'static str, String> {
        let (mut snapshot, observed) = service
            .refresh_setting(self.id, self.change)
            .await
            .map_err(|err| err.to_string())?;
        if !self.apply(&mut snapshot)? && observed {
            return Ok("unchanged");
        }
        service
            .write_setting(self.id, self.change)
            .await
            .map_err(|err| err.to_string())?;
        let Ok((mut refreshed, true)) = service.refresh_setting(self.id, self.change).await else {
            return Ok("accepted");
        };
        Ok(if matches!(self.apply(&mut refreshed), Ok(false)) {
            "applied"
        } else {
            "accepted"
        })
    }

    pub fn apply(self, snap: &mut PipeWireSnapshot) -> Result<bool, String> {
        if self.stream {
            let stream = snap
                .streams
                .iter_mut()
                .find(|s| s.id == self.id)
                .ok_or("unknown stream")?;
            self.check_default(false)?;
            return Ok(self.update(
                &mut stream.volume,
                &mut stream.volume_pct,
                &mut stream.muted,
            ));
        }
        let sink = match self.change {
            Change::Default { sink } => sink,
            _ => snap.sinks.iter().any(|s| s.id == self.id),
        };
        let (devices, default) = if sink {
            (&mut snap.sinks, &mut snap.default_sink_id)
        } else {
            (&mut snap.sources, &mut snap.default_source_id)
        };
        let device = devices
            .iter_mut()
            .find(|d| d.id == self.id)
            .ok_or(UNKNOWN_DEVICE_ERROR)?;
        let current = *default == Some(self.id);
        self.check_default(current)?;
        if matches!(self.change, Change::Default { .. }) {
            if !current {
                *default = Some(self.id);
                for device in devices {
                    device.is_default = device.id == self.id;
                }
            }
            return Ok(!current);
        }
        Ok(self.update(
            &mut device.volume,
            &mut device.volume_pct,
            &mut device.muted,
        ))
    }

    fn check_default(self, current: bool) -> Result<(), String> {
        if self.require_default && !current {
            return Err(NOT_DEFAULT_ERROR.into());
        }
        Ok(())
    }

    fn update(self, volume: &mut f64, pct: &mut u16, muted: &mut bool) -> bool {
        match self.change {
            Change::Muted(value) => std::mem::replace(muted, value) != value,
            Change::Volume(value) => {
                if format!("{volume:.4}") == format!("{value:.4}") {
                    return false;
                }
                *pct = volume_to_percent(value);
                *volume = value;
                true
            }
            Change::Default { .. } => unreachable!(),
        }
    }

    pub fn reply(self, status: &str) -> serde_json::Value {
        let mut reply = serde_json::json!({"ok":true,"id":self.id,"status":status});
        match self.change {
            Change::Muted(value) => reply["muted"] = value.into(),
            Change::Volume(value) => reply["volume"] = value.into(),
            Change::Default { .. } => {}
        }
        reply
    }
}
