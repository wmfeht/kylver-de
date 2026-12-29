// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceConfig {
    pub diffuse_backdrop: bool,
    pub live_preview_on_navigate: bool,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            diffuse_backdrop: true,
            live_preview_on_navigate: true,
        }
    }
}

impl AppearanceConfig {
    #[must_use]
    pub const fn normalized(self) -> Self {
        self
    }
}
