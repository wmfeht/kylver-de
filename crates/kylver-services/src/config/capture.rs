// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

pub const DEFAULT_ANNOTATE_COMMAND: &str = "satty --filename {input} --output-filename {output}";

fn default_annotate_command() -> String {
    DEFAULT_ANNOTATE_COMMAND.to_owned()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CaptureConfig {
    #[serde(default = "default_annotate_command")]
    pub annotate_command: String,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            annotate_command: default_annotate_command(),
        }
    }
}

impl CaptureConfig {
    #[must_use]
    pub fn normalized(mut self) -> Self {
        let trimmed = self.annotate_command.trim();
        self.annotate_command = if trimmed.is_empty() {
            default_annotate_command()
        } else {
            trimmed.to_owned()
        };
        self
    }
}
