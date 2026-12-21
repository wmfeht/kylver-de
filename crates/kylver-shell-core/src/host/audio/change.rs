// SPDX-License-Identifier: MIT

use kylver_services::PipeWireSnapshot;
use kylver_services::pipewire::volume_to_percent;

use super::{SettingsRequest, parse_bool_arg, parse_u32_arg, parse_volume_arg};

#[derive(Clone, Copy)]
pub(super) enum Change {
    Default { sink: bool },
    Volume(f64),
    Muted(bool),
}

#[derive(Clone, Copy)]
pub(super) struct Edit {
    pub id: u32,
    pub change: Change,
    stream: bool,
    pub require_default: bool,
}

impl Edit {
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
            .ok_or("unknown audio device")?;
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
            return Err("audio device is no longer the default".into());
        }
        Ok(())
    }

    fn update(self, volume: &mut f64, pct: &mut u16, muted: &mut bool) -> bool {
        match self.change {
            Change::Muted(value) => std::mem::replace(muted, value) != value,
            Change::Volume(value) => {
                *pct = volume_to_percent(value);
                std::mem::replace(volume, value) != value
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
