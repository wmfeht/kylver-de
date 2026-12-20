// SPDX-License-Identifier: MIT

//! PulseAudio compatibility JSON decoding.
use super::{
    AudioDevice, AudioStream, AudioStreamDirection, ServiceError, clamp_volume, volume_to_percent,
};

fn pactl_id(entry: &serde_json::Value) -> Option<u32> {
    let props = entry.get("properties");
    props
        .and_then(|p| p.get("object.id"))
        .and_then(|v| {
            v.as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .or_else(|| v.as_str().and_then(|s| s.parse::<u32>().ok()))
        })
        .or_else(|| {
            entry
                .get("index")
                .and_then(serde_json::Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
        })
}

/// Parses `pactl --format=json list sinks` or `list sources` output into [`AudioDevice`] entries.
///
/// # Errors
/// Returns [`ServiceError::Json`] if `raw` is not valid JSON.
pub fn parse_pactl_devices_json(
    raw: &str,
    default_name: Option<&str>,
) -> Result<Vec<AudioDevice>, ServiceError> {
    let entries: Vec<serde_json::Value> = serde_json::from_str(raw)?;
    let mut devices = Vec::with_capacity(entries.len());

    for entry in entries {
        let props = entry.get("properties");
        let id = pactl_id(&entry);
        let Some(id) = id else { continue };

        let name = entry
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if name.ends_with(".monitor") {
            continue;
        }
        let description = entry
            .get("description")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&name)
            .to_owned();
        let muted = entry
            .get("mute")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let volume = parse_pactl_volume(entry.get("volume"));
        let volume_pct = volume_to_percent(volume);
        let is_default = default_name == Some(name.as_str());
        let active_port = entry
            .get("active_port")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let profile = props
            .and_then(|p| p.get("device.profile.description"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let state = entry
            .get("state")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown")
            .to_ascii_lowercase();

        devices.push(AudioDevice {
            id,
            name,
            description,
            volume,
            volume_pct,
            muted,
            is_default,
            active_port,
            profile,
            state,
        });
    }

    devices.sort_by_key(|d| (!d.is_default, d.id));
    Ok(devices)
}

/// Parses `pactl --format=json list sink-inputs` or `list source-outputs` into [`AudioStream`]
/// entries.
///
/// # Errors
/// Returns [`ServiceError::Json`] if `raw` is not valid JSON.
pub fn parse_pactl_streams_json(
    raw: &str,
    direction: AudioStreamDirection,
) -> Result<Vec<AudioStream>, ServiceError> {
    let entries: Vec<serde_json::Value> = serde_json::from_str(raw)?;
    let mut streams = Vec::with_capacity(entries.len());

    for entry in entries {
        let props = entry.get("properties");
        let id = pactl_id(&entry);
        let Some(id) = id else { continue };

        let get_prop = |k: &str| -> Option<String> {
            props
                .and_then(|p| p.get(k))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };

        let app_name =
            get_prop("application.name").or_else(|| get_prop("application.process.binary"));
        let name = get_prop("node.name")
            .or_else(|| app_name.clone())
            .unwrap_or_else(|| format!("stream-{id}"));
        let description = get_prop("media.name")
            .or_else(|| app_name.clone())
            .unwrap_or_else(|| name.clone());
        let muted = entry
            .get("mute")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let volume = parse_pactl_volume(entry.get("volume"));
        let volume_pct = volume_to_percent(volume);
        let corked = entry
            .get("corked")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);

        streams.push(AudioStream {
            id,
            name,
            description,
            app_name,
            sec_pid: None,
            direction,
            volume,
            volume_pct,
            muted,
            state: if corked { "idle" } else { "running" }.to_owned(),
        });
    }

    streams.sort_by_key(|s| s.id);
    Ok(streams)
}

fn parse_pactl_volume(volume_val: Option<&serde_json::Value>) -> f64 {
    let Some(obj) = volume_val.and_then(serde_json::Value::as_object) else {
        return 1.0;
    };
    let mut sum = 0.0;
    let mut count = 0usize;
    for pct in obj.values().filter_map(channel_percent) {
        sum += pct / 100.0;
        count += 1;
    }
    if count == 0 {
        return 1.0;
    }
    clamp_volume(sum / (count as f64))
}

fn channel_percent(ch: &serde_json::Value) -> Option<f64> {
    let pct = ch
        .get("value_percent")?
        .as_str()?
        .trim()
        .strip_suffix('%')?;
    pct.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}
