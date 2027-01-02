// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, HashMap};
use std::os::fd::AsFd;

use kylver_compositor::state::{ClientState, KylverState};
use kylver_protocol::desktop_widgets::{
    DesktopCapabilities, DesktopMeshRecord, DesktopSceneHeader, DesktopSceneRevision,
    DesktopTrackRecord, DesktopWidgetRecord, MeshPointWire, TrackEasingWire, TrackKindWire,
    TrackPropertyKind, WIDGET_FLAG_PRIVATE, WIDGET_FLAG_VISIBLE, WireRect,
};
use kylver_protocol::shm_ring::{RING_SLOTS, RingLayout, RingRegionSpec, ShmRingWriter};
use kylver_protocol::wayland::client::{
    kylver_shell_manager_v1::{self, KylverShellManagerV1},
    kylver_shell_panel_v1::{self, KylverShellPanelV1},
};
use smithay::reexports::wayland_server::{Client, Display};
use tear_host::Failure;
use wayland_client::protocol::{wl_compositor, wl_output, wl_region, wl_registry, wl_surface};
use wayland_client::{Connection, EventQueue, QueueHandle, delegate_noop};

use crate::wl_dispatch;
use crate::wl_pump::insert_pair_client;

use super::{InputRegionMode, RingKind};

#[derive(Default)]
pub struct DesktopPanelEvents {
    pub configures: Vec<(u32, u32, u32, String)>,
    pub closed: bool,
    pub frame_dones: Vec<(u32, u32)>,
    pub visibility: Vec<(String, u32, u32, u32, bool)>,
    pub frame_samples: Vec<(String, u32, u32, u32)>,
    pub presented: Vec<(u32, u32, u32, u32)>,
    pub rejected: Vec<(u32, u32, u32, String)>,
}

pub struct TrackedDesktopPanel {
    pub tag: u32,
    pub panel_key: String,
    pub surface: wl_surface::WlSurface,
    pub panel: KylverShellPanelV1,
    pub is_desktop_role: bool,
    pub ring: Option<ShmRingWriter>,
    pub ring_version: Option<u32>,
    pub in_flight: BTreeMap<u32, u32>,
    pub frame_done_cursor: usize,
    pub next_frame_seq: u32,
    pub next_scene_seq: u64,
    pub generation: u64,
    pub last_valid_scene: Option<(u64, u64, bool)>,
    pub input_region: InputRegionMode,
    pub expect_atlas_resync: bool,
    pub expect_clear_backing: bool,
    pub expected_rejected: usize,
    pub expected_presented_min: usize,
    pub sub_max_hz: Option<u32>,
}

impl TrackedDesktopPanel {
    pub fn pick_free_slot(&self) -> Option<u32> {
        (0..RING_SLOTS as u32).find(|slot| !self.in_flight.values().any(|&s| s == *slot))
    }

    pub fn record_commit(&mut self, slot_idx: u32, frame_seq: u32) {
        self.in_flight.insert(frame_seq, slot_idx);
    }

    pub fn destroy(self) {
        self.panel.destroy();
        self.surface.destroy();
    }
}

#[derive(Default)]
pub struct DesktopClientData {
    pub bind_version: u32,
    pub compositor: Option<wl_compositor::WlCompositor>,
    pub shell_mgr: Option<KylverShellManagerV1>,
    pub outputs: Vec<(wl_output::WlOutput, Option<String>)>,
    pub capabilities: Vec<DesktopCapabilities>,
    pub panels: HashMap<u32, DesktopPanelEvents>,
    pub state_snapshots: usize,
}

pub struct ConnectedDesktopClient {
    pub _server_client: Client,
    pub conn: Connection,
    pub queue: EventQueue<DesktopClientData>,
    pub qh: QueueHandle<DesktopClientData>,
    pub data: DesktopClientData,
    pub panels: Vec<TrackedDesktopPanel>,
    pub next_tag: u32,
}

impl ConnectedDesktopClient {
    pub fn connect(display: &mut Display<KylverState>, bind_version: u32) -> Result<Self, Failure> {
        let (server_client, conn) = insert_pair_client(display, ClientState::trusted_shell())?;
        let queue = conn.new_event_queue::<DesktopClientData>();
        let qh = queue.handle();
        let data = DesktopClientData {
            bind_version,
            ..DesktopClientData::default()
        };
        let _reg = conn.display().get_registry(&qh, ());
        Ok(Self {
            _server_client: server_client,
            conn,
            queue,
            qh,
            data,
            panels: Vec::new(),
            next_tag: 1,
        })
    }

    pub fn alloc_tag(&mut self) -> u32 {
        let t = self.next_tag;
        self.next_tag = self.next_tag.saturating_add(1);
        t
    }
}

wl_dispatch!(DesktopClientData, wl_registry::WlRegistry, () => on_registry(proxy, queue));
wl_dispatch!(DesktopClientData, wl_output::WlOutput, usize => on_output(data));
wl_dispatch!(DesktopClientData, KylverShellManagerV1, () => on_manager);
wl_dispatch!(DesktopClientData, KylverShellPanelV1, u32 => on_panel(data));

fn on_registry(
    state: &mut DesktopClientData,
    event: wl_registry::Event,
    reg: &wl_registry::WlRegistry,
    qh: &QueueHandle<DesktopClientData>,
) {
    let wl_registry::Event::Global {
        name,
        interface,
        version,
    } = event
    else {
        return;
    };
    match interface.as_str() {
        "wl_compositor" => state.compositor = Some(reg.bind(name, version.min(6), qh, ())),
        "kylver_shell_manager_v1" => {
            let bind_v = version.min(state.bind_version);
            state.shell_mgr = Some(reg.bind(name, bind_v, qh, ()));
        }
        "wl_output" => {
            let idx = state.outputs.len();
            let out = reg.bind(name, version.min(4), qh, idx);
            state.outputs.push((out, None));
        }
        _ => {}
    }
}

fn on_output(state: &mut DesktopClientData, event: wl_output::Event, idx: usize) {
    if let wl_output::Event::Name { name } = event
        && let Some(slot) = state.outputs.get_mut(idx)
    {
        slot.1 = Some(name);
    }
}

fn on_manager(state: &mut DesktopClientData, event: kylver_shell_manager_v1::Event) {
    match event {
        kylver_shell_manager_v1::Event::StateSnapshot { .. }
        | kylver_shell_manager_v1::Event::StateSnapshotFd { .. } => {
            state.state_snapshots += 1;
        }
        kylver_shell_manager_v1::Event::DesktopCapabilities {
            feature_bits,
            max_widgets,
            max_meshes,
            max_tracks,
            max_payload_bytes,
        } => {
            state.capabilities.push(DesktopCapabilities {
                feature_bits,
                max_widgets,
                max_meshes,
                max_tracks,
                max_payload_bytes,
            });
        }
        _ => {}
    }
}

fn on_panel(state: &mut DesktopClientData, event: kylver_shell_panel_v1::Event, tag: u32) {
    let entry = state.panels.entry(tag).or_default();
    match event {
        kylver_shell_panel_v1::Event::Configure {
            width,
            height,
            scale_120,
            output_name,
        } => entry
            .configures
            .push((width, height, scale_120, output_name)),
        kylver_shell_panel_v1::Event::Closed => entry.closed = true,
        kylver_shell_panel_v1::Event::FrameDone {
            slot_idx,
            frame_seq,
        } => entry.frame_dones.push((slot_idx, frame_seq)),
        kylver_shell_panel_v1::Event::DesktopVisibility {
            output_name,
            generation,
            visible_mask_lo,
            visible_mask_hi,
            fully_occluded,
        } => entry.visibility.push((
            output_name,
            generation,
            visible_mask_lo,
            visible_mask_hi,
            fully_occluded != 0,
        )),
        kylver_shell_panel_v1::Event::DesktopFrameSample {
            output_name,
            generation,
            now_ms,
            dt_ms,
        } => entry
            .frame_samples
            .push((output_name, generation, now_ms, dt_ms)),
        kylver_shell_panel_v1::Event::DesktopPresented {
            scene_seq,
            generation,
            completed_tracks_mask_lo,
            completed_tracks_mask_hi,
        } => entry.presented.push((
            scene_seq,
            generation,
            completed_tracks_mask_lo,
            completed_tracks_mask_hi,
        )),
        kylver_shell_panel_v1::Event::DesktopRejected {
            scene_seq,
            generation,
            record_index,
            reason,
        } => entry
            .rejected
            .push((scene_seq, generation, record_index, reason)),
        _ => {}
    }
}

delegate_noop!(DesktopClientData: ignore wl_compositor::WlCompositor);
delegate_noop!(DesktopClientData: ignore wl_surface::WlSurface);
delegate_noop!(DesktopClientData: ignore wl_region::WlRegion);

pub fn make_ring(kind: RingKind) -> Result<(ShmRingWriter, u32), Failure> {
    let layout = match kind {
        RingKind::V1Compat => RingLayout::new(8, 32, 32),
        RingKind::V2Compat => RingLayout::with_image_region(8, 32, 32, 2048),
        RingKind::V3Desktop => RingLayout::from_region_spec(RingRegionSpec {
            max_instances: 16,
            atlas_width: 64,
            atlas_max_height: 64,
            image_region_bytes: 0,
            desktop_region_bytes: 16_384,
        }),
        RingKind::V3WithImages => RingLayout::from_region_spec(RingRegionSpec {
            max_instances: 16,
            atlas_width: 64,
            atlas_max_height: 64,
            image_region_bytes: 4096,
            desktop_region_bytes: 16_384,
        }),
    }
    .map_err(|e| Failure::assert("ring-layout", format!("RingLayout error: {e}")))?;
    let ver = layout.to_header().version;
    let writer = ShmRingWriter::create("tear-dw989-ring", layout)
        .map_err(|e| Failure::assert("ring-create", format!("ShmRingWriter error: {e}")))?;
    Ok((writer, ver))
}

pub fn attach_writer_to_panel(
    panel: &KylverShellPanelV1,
    writer: &ShmRingWriter,
) -> Result<(), Failure> {
    let fd = writer
        .try_clone_fd()
        .map_err(|e| Failure::assert("ring-fd", format!("try_clone_fd error: {e}")))?;
    panel.attach_ring(fd.as_fd(), writer.byte_size_u32());
    Ok(())
}

fn pt(pos: [f32; 2], rgb: [f32; 3]) -> MeshPointWire {
    MeshPointWire {
        x: pos[0],
        y: pos[1],
        r: rgb[0],
        g: rgb[1],
        b: rgb[2],
        a: 1.0,
    }
}

pub fn sample_scene(scene_seq: u64, generation: u64, private: bool) -> DesktopSceneRevision {
    let rect = WireRect::new(40.0, 40.0, 200.0, 200.0);
    let flags = WIDGET_FLAG_VISIBLE | if private { WIDGET_FLAG_PRIVATE } else { 0 };
    DesktopSceneRevision {
        header: DesktopSceneHeader {
            scene_seq,
            generation,
            resource_epoch: 1,
            widget_count: 1,
            mesh_count: 1,
            track_count: 1,
            draw_range_count: 0,
        },
        widgets: vec![DesktopWidgetRecord {
            placement_slot: 0,
            placement_id_hash: 7,
            bounds: rect,
            z_order: 0,
            opacity: 1.0,
            flags,
            draw_range_start: 0,
            draw_range_len: 0,
            clip_depth: 0,
        }],
        meshes: vec![DesktopMeshRecord {
            widget_slot: 0,
            mesh_index: 0,
            rows: 2,
            cols: 2,
            bounds: rect,
            clip_rect: rect,
            clip_radius: 0.0,
            opacity: 1.0,
            points: vec![
                pt([0.0, 0.0], [0.1, 0.2, 0.8]),
                pt([1.0, 0.0], [0.8, 0.2, 0.8]),
                pt([0.0, 1.0], [0.1, 0.9, 0.5]),
                pt([1.0, 1.0], [0.9, 0.7, 0.2]),
            ],
        }],
        tracks: vec![DesktopTrackRecord {
            widget_slot: 0,
            node_key_hash: 11,
            property_kind: TrackPropertyKind::Opacity,
            track_kind: TrackKindWire::Tween,
            start_ms: 100,
            duration_ms: 1000,
            easing: TrackEasingWire::Linear,
            flags: 0,
            rest_value: 1.0,
            from_value: 0.0,
            target_value: 1.0,
            keyframes: Vec::new(),
        }],
        draw_ranges: Vec::new(),
    }
}
