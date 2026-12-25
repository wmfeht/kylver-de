// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SystemBellMode {
    #[default]
    Sound,
    Visual,
    Both,
    Off,
}

impl SystemBellMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sound => "sound",
            Self::Visual => "visual",
            Self::Both => "both",
            Self::Off => "off",
        }
    }

    #[must_use]
    pub const fn plays_sound(self) -> bool {
        matches!(self, Self::Sound | Self::Both)
    }

    #[must_use]
    pub const fn shows_visual(self) -> bool {
        matches!(self, Self::Visual | Self::Both)
    }
}
