// SPDX-License-Identifier: MIT

use std::time::Duration;

use kylver_services::pipewire::clamp_volume;

pub(crate) const AUDIO_VOLUME_HOLDOFF: Duration = Duration::from_millis(1500);

pub(super) enum DefaultDevice {
    Sink,
    Source,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AudioTarget {
    Device(u32),
    Stream(u32),
}

impl AudioTarget {
    pub(crate) fn volume(&self, volume: f64) -> Result<f64, String> {
        if !volume.is_finite() {
            let message = match self {
                Self::Device(_) => "Audio volume must be finite",
                Self::Stream(_) => "Audio stream volume must be finite",
            };
            return Err(message.to_owned());
        }
        Ok(clamp_volume(volume))
    }
}
