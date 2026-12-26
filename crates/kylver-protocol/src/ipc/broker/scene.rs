// SPDX-License-Identifier: MIT

use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub use super::live::{
    LIVE_ALLOWED_CAPABILITIES, LIVE_DEFAULT_DURATION_S, LIVE_FRAME_BYTES, LIVE_MAX_CAPABILITIES,
    LIVE_MAX_CAPTURE_BYTES, LIVE_MAX_DURATION_S, LIVE_PROTOCOL_VERSION, LiveActionResult,
    LiveDesktopAction, LiveDesktopSnapshot, LiveEvent, LiveInputEvent, LiveOutputInfo,
    LiveOverviewInfo, LivePointerButton, LiveRequest, LiveWindowAction, LiveWindowInfo,
    create_sealed_memfd, is_connected_stream_socket, is_named_stream_socket,
    is_sealed_memfd_within, is_valid_session_id, live_channel_socket_path, normalize_isolation,
    receive_live_frame, send_frame_with_fd, send_live_event_with_fd, send_live_request_with_fd,
    validate_capabilities, validate_duration_s,
};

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
#[serde(deny_unknown_fields)]
pub struct InspectWindow {
    pub version: u32,
    pub grant: NonZeroU64,
    pub window: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowScene {
    pub scope: InspectWindow,
    pub structural_revision: u64,
    pub output_id: u64,
    pub output_epoch: u64,
    pub bounds_logical: [i32; 4],
    pub scale_120: u32,
    pub focused: bool,
    pub keyboard_owner: bool,
    pub pointer_target: bool,
    pub blocking_modal: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InspectOutput {
    pub version: u32,
    pub grant: NonZeroU64,
    pub output: NonZeroU64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputScene {
    pub scope: InspectOutput,
    pub structural_revision: u64,
    pub output_id: u64,
    pub output_epoch: u64,
    pub bounds_logical: [i32; 4],
    pub usable_bounds_logical: [i32; 4],
    pub exclusive_zones: [i32; 4],
    pub scale_120: u32,
    pub transform: u8,
    pub active_workspace: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum Event {
    Panel(PanelScene),
    Window(WindowScene),
    WindowUpdate { scene: WindowScene, revision: u64 },
    Output(OutputScene),
    Refreshing,
    Revoked,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::automation::{read_frame, write_frame};

    #[test]
    fn broker_scene_routing_fits_the_bounded_scene_frame() {
        let event = Event::Panel(PanelScene {
            scope: InspectPanel {
                version: VERSION,
                grant: NonZeroU64::MAX,
                panel: NonZeroU64::MAX,
            },
            structural_revision: u64::MAX,
            shell_generation: u64::MAX,
            wl_surface_id: u32::MAX,
            output_id: u64::MAX,
            output_epoch: u64::MAX,
            origin_logical: [i32::MIN; 2],
            size_logical: [u32::MAX; 2],
            scale_120: u32::MAX,
            last_frame_seq: Some(u32::MAX),
            routing: PanelRouting::default(),
        });
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &event, FRAME_BYTES).expect("bounded scene");
        assert_eq!(
            read_frame(&mut bytes.as_slice(), FRAME_BYTES).expect("decode"),
            Some(event)
        );
    }

    #[test]
    fn broker_scene_window_is_bounded_and_distinct_from_panels() {
        let scope = InspectWindow {
            version: VERSION,
            grant: NonZeroU64::MAX,
            window: u64::MAX,
        };
        let scene = WindowScene {
            scope,
            structural_revision: u64::MAX,
            output_id: u64::MAX,
            output_epoch: u64::MAX,
            bounds_logical: [i32::MIN; 4],
            scale_120: u32::MAX,
            focused: false,
            keyboard_owner: false,
            pointer_target: false,
            blocking_modal: false,
        };
        for event in [
            Event::Window(scene),
            Event::WindowUpdate {
                scene,
                revision: u64::MAX,
            },
        ] {
            let mut bytes = Vec::new();
            write_frame(&mut bytes, &event, FRAME_BYTES).expect("bounded scene");
            assert_eq!(
                read_frame(&mut bytes.as_slice(), FRAME_BYTES).expect("decode"),
                Some(event)
            );
            let mut extra = serde_json::to_value(event).expect("event");
            extra["title"] = "private".into();
            assert!(serde_json::from_value::<Event>(extra).is_err());
        }
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &scope, FRAME_BYTES).expect("window");
        assert!(read_frame::<InspectPanel>(&mut bytes.as_slice(), FRAME_BYTES).is_err());
        assert!(read_frame::<InspectOutput>(&mut bytes.as_slice(), FRAME_BYTES).is_err());
        let mixed = br#"{"version":1,"grant":1,"window":1,"panel":1}"#;
        assert!(serde_json::from_slice::<InspectWindow>(mixed).is_err());
    }

    #[test]
    fn broker_scene_output_is_bounded_and_distinct_from_panels_and_windows() {
        let scope = InspectOutput {
            version: VERSION,
            grant: NonZeroU64::MAX,
            output: NonZeroU64::MAX,
        };
        let event = Event::Output(OutputScene {
            scope,
            structural_revision: u64::MAX,
            output_id: u64::MAX,
            output_epoch: u64::MAX,
            bounds_logical: [i32::MIN; 4],
            usable_bounds_logical: [i32::MIN; 4],
            exclusive_zones: [i32::MAX; 4],
            scale_120: u32::MAX,
            transform: u8::MAX,
            active_workspace: u32::MAX,
        });
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &event, FRAME_BYTES).expect("bounded output scene");
        assert_eq!(
            read_frame(&mut bytes.as_slice(), FRAME_BYTES).expect("decode"),
            Some(event)
        );
        let mut extra = serde_json::to_value(event).expect("event");
        extra["name"] = "DP-1".into();
        assert!(serde_json::from_value::<Event>(extra).is_err());

        bytes.clear();
        write_frame(&mut bytes, &scope, FRAME_BYTES).expect("output scope");
        assert!(read_frame::<InspectPanel>(&mut bytes.as_slice(), FRAME_BYTES).is_err());
        assert!(read_frame::<InspectWindow>(&mut bytes.as_slice(), FRAME_BYTES).is_err());
        let mixed = br#"{"version":1,"grant":1,"output":1,"panel":1}"#;
        assert!(serde_json::from_slice::<InspectOutput>(mixed).is_err());
        let zero = br#"{"version":1,"grant":1,"output":0}"#;
        assert!(serde_json::from_slice::<InspectOutput>(zero).is_err());
    }
}
