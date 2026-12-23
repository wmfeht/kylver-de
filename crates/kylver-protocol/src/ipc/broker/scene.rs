// SPDX-License-Identifier: MIT

use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

#[cfg(debug_assertions)]
mod consent;
#[cfg(debug_assertions)]
pub use consent::{ConsentBar, receive_request, send_consent};

pub const VERSION: u32 = 1;
pub const FRAME_BYTES: usize = 512;
pub const HANDSHAKE: Duration = Duration::from_secs(1);
pub const PANEL_PROMPT_SECONDS: u64 = 15;
pub const PANEL_READ_SECONDS: u64 = 10;
pub const PANEL_READ_LIMIT: u16 = 8;

#[must_use]
pub fn path(control: &Path) -> PathBuf {
    let mut name = super::readiness_path(control).into_os_string();
    name.push(".scene");
    name.into()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShowActivity {
    pub version: u32,
    pub activity: NonZeroU64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InspectPanel {
    pub version: u32,
    pub grant: NonZeroU64,
    pub panel: NonZeroU64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PanelRouting {
    pub keyboard_owner: bool,
    pub pointer_target: bool,
    pub blocking_modal: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PanelScene {
    pub scope: InspectPanel,
    pub structural_revision: u64,
    pub shell_generation: u64,
    pub wl_surface_id: u32,
    pub output_id: u64,
    pub output_epoch: u64,
    pub origin_logical: [i32; 2],
    pub size_logical: [u32; 2],
    pub scale_120: u32,
    pub last_frame_seq: Option<u32>,
    pub routing: PanelRouting,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum Event {
    Panel(PanelScene),
    Presented {
        activity: NonZeroU64,
    },
    #[cfg(debug_assertions)]
    Refreshing,
    Revoked,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::automation::{read_frame, write_frame};

    #[test]
    fn scene_activity_is_distinct_from_panel_inspection() {
        let request = ShowActivity {
            version: VERSION,
            activity: NonZeroU64::MIN,
        };
        let mut frame = Vec::new();
        write_frame(&mut frame, &request, FRAME_BYTES).expect("activity");
        assert_eq!(frame, b"{\"version\":1,\"activity\":1}\n");
        assert!(read_frame::<InspectPanel>(&mut frame.as_slice(), FRAME_BYTES).is_err());
        for bytes in [
            "{\"version\":1,\"activity\":0}\n",
            "{\"version\":1,\"activity\":2,\"grant\":1,\"panel\":2}\n",
            "{\"version\":1,\"activity\":2,\"activity\":2}\n",
        ] {
            assert!(read_frame::<ShowActivity>(&mut bytes.as_bytes(), FRAME_BYTES).is_err());
        }
        frame.clear();
        let receipt = Event::Presented {
            activity: request.activity,
        };
        write_frame(&mut frame, &receipt, FRAME_BYTES).expect("receipt");
        assert_eq!(frame, b"{\"event\":\"presented\",\"activity\":1}\n");
    }
}
