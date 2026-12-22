// SPDX-License-Identifier: MIT

use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 1;
pub const FRAME_BYTES: usize = 512;
pub const HANDSHAKE: Duration = Duration::from_secs(1);

#[must_use]
pub fn path(control: &Path) -> PathBuf {
    let mut name = super::readiness_path(control).into_os_string();
    name.push(".scene");
    name.into()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InspectPanel {
    pub version: u32,
    pub grant: NonZeroU64,
    pub panel: NonZeroU64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PanelScene {
    pub scope: InspectPanel,
    pub structural_revision: u64,
    pub shell_generation: u64,
    pub origin_logical: [i32; 2],
    pub size_logical: [u32; 2],
    pub scale_120: u32,
    pub last_frame_seq: Option<u32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum Event {
    Panel(PanelScene),
    Revoked,
}
