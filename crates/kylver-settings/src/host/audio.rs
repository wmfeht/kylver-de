// SPDX-License-Identifier: MIT

//! PipeWire device and stream controls shared by both host backends.

use kylver_services::pipewire::clamp_volume;

pub(super) enum DefaultDevice {
    Sink,
    Source,
}

pub(super) enum AudioTarget {
    Device(u32),
    Stream(u32),
}

impl AudioTarget {
    pub(super) fn volume(&self, volume: f64) -> Result<f64, String> {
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
