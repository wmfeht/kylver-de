// SPDX-License-Identifier: MIT

//! Real Rune frames submitted to the shell protocol through a memfd ring.

use std::os::fd::AsFd;

use kylver_compositor::state::ClientState;
use kylver_protocol::{
    shm_ring::{FrameCommitMeta, PanelGlassSpec, RingLayout, ShmRingWriter},
    wayland::client::{
        kylver_shell_manager_v1::{
            self, Edge, KeyboardInteractivity, KylverShellManagerV1, PanelLayer, PanelRole,
        },
        kylver_shell_panel_v1::{self, KylverShellPanelV1},
    },
};
use rune::{
    Color, Cx, El, Env, FontSmoothing, Runtime, TextStyle, col, el, text, text::ATLAS_SIZE,
};
use wayland_client::{
    QueueHandle, delegate_dispatch, delegate_noop,
    protocol::{
        wl_compositor::WlCompositor,
        wl_registry::{self, WlRegistry},
        wl_surface::WlSurface,
    },
};

use super::{
    HandleEvent, TestDispatch,
    clients::{Client, Server},
};

#[derive(Default)]
pub(super) struct Shell {
    compositor: Option<WlCompositor>,
    manager: Option<KylverShellManagerV1>,
    pub gpu_reset_count: u32,
    frame_done_count: u32,
    pub capture_commands: Vec<(String, String)>,
}

impl Server {
    pub fn shell(&mut self) -> Client<Shell> {
        let client = Client::<Shell>::connect(self, ClientState::trusted_shell());
        assert!(client.events.compositor.is_some());
        assert!(client.events.manager.is_some());
        client
    }
}

delegate_dispatch!(Shell: [WlRegistry: ()] => TestDispatch);
delegate_dispatch!(Shell: [KylverShellManagerV1: ()] => TestDispatch);
delegate_dispatch!(Shell: [KylverShellPanelV1: ()] => TestDispatch);
delegate_noop!(Shell: ignore WlCompositor);
delegate_noop!(Shell: ignore WlSurface);

impl HandleEvent<WlRegistry> for Shell {
    fn handle(&mut self, registry: &WlRegistry, event: wl_registry::Event, qh: &QueueHandle<Self>) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        if interface == "wl_compositor" && self.compositor.is_none() {
            self.compositor = Some(registry.bind(name, version.min(5), qh, ()));
        } else if interface == "kylver_shell_manager_v1" && self.manager.is_none() {
            self.manager = Some(registry.bind(name, version.min(1), qh, ()));
        }
    }
}

impl HandleEvent<KylverShellManagerV1> for Shell {
    fn handle(
        &mut self,
        _: &KylverShellManagerV1,
        event: kylver_shell_manager_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        match event {
            kylver_shell_manager_v1::Event::GpuReset => self.gpu_reset_count += 1,
            kylver_shell_manager_v1::Event::CaptureCommand { action, args_json } => {
                self.capture_commands.push((action, args_json));
            }
            _ => {}
        }
    }
}

impl HandleEvent<KylverShellPanelV1> for Shell {
    fn handle(
        &mut self,
        _: &KylverShellPanelV1,
        event: kylver_shell_panel_v1::Event,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, kylver_shell_panel_v1::Event::FrameDone { .. }) {
            self.frame_done_count += 1;
        }
    }
}

pub(super) const OPAQUE: PanelGlassSpec = PanelGlassSpec {
    blur_px: 0,
    opacity_u8: 255,
};

pub(super) struct PanelSpec {
    pub key: &'static str,
    pub layer: PanelLayer,
    pub role: PanelRole,
    pub geom: (i32, i32, u32, u32),
    pub bg: [f32; 4],
    pub label: &'static str,
    pub glass: PanelGlassSpec,
    pub visible: bool,
}

#[derive(Clone)]
struct PanelModel {
    bg: Color,
    label: &'static str,
}

fn panel_view(model: &PanelModel, _: &mut Cx<PanelModel>) -> El {
    col().w_full().h_full().fill(model.bg).child(
        el().w_full().h(28.0).child(
            text(model.label)
                .font(TextStyle::new(16.0, 700.0))
                .color(Color::WHITE),
        ),
    )
}

impl PanelSpec {
    fn runtime(&self) -> Runtime<PanelModel> {
        let [r, g, b, a] = self.bg;
        let mut runtime = Runtime::new(
            PanelModel {
                bg: Color { r, g, b, a },
                label: self.label,
            },
            panel_view,
            (self.geom.2 as f32, self.geom.3 as f32),
            Env::new(true, 1.0),
        );
        runtime.set_font_smoothing(FontSmoothing::Off);
        runtime.set_transparent(true);
        let _ = runtime.frame(0.0);
        runtime
    }
}

pub(super) struct MountedPanel {
    _surface: WlSurface,
    pub panel: KylverShellPanelV1,
    writer: ShmRingWriter,
    runtime: Runtime<PanelModel>,
    glass: PanelGlassSpec,
    next_seq: u32,
}

impl Client<Shell> {
    pub fn mount(&mut self, server: &mut Server, spec: PanelSpec) -> MountedPanel {
        let qh = self.queue.handle();
        let compositor = self.events.compositor.as_ref().expect("wl_compositor");
        let manager = self
            .events
            .manager
            .as_ref()
            .expect("kylver_shell_manager_v1");
        let surface = compositor.create_surface(&qh, ());
        let panel = manager.create_panel(
            &surface,
            None,
            spec.role,
            spec.layer,
            spec.key.to_owned(),
            &qh,
            (),
        );
        panel.set_geometry(spec.geom.0, spec.geom.1, spec.geom.2, spec.geom.3);
        panel.set_exclusive_zone(Edge::None, 0);
        panel.set_keyboard_interactivity(KeyboardInteractivity::None);
        panel.set_visible(u32::from(spec.visible));

        let runtime = spec.runtime();
        let layout = RingLayout::new(1024, ATLAS_SIZE, 256).expect("ring layout");
        let writer = ShmRingWriter::create(spec.key, layout).expect("create memfd ring");
        let mut mounted = MountedPanel {
            _surface: surface,
            panel,
            writer,
            runtime,
            glass: spec.glass,
            next_seq: 1,
        };
        let frame = mounted.write_frame(0, AtlasUpload::Dirty);
        let ring_fd = mounted.writer.try_clone_fd().expect("clone ring fd");
        mounted.panel.attach_ring(
            ring_fd.as_fd(),
            u32::try_from(mounted.writer.byte_size()).expect("ring bytes fit u32"),
        );
        mounted.commit(frame);
        self.pump(server);
        mounted
    }
}

enum AtlasUpload {
    Dirty,
    Full,
}

impl MountedPanel {
    /// Simulate the shell re-uploading all glyphs after `gpu_reset`.
    pub fn commit_full_atlas_frame(&mut self, slot_idx: u32) {
        let _ = self.runtime.frame(0.0);
        let frame = self.write_frame(slot_idx, AtlasUpload::Full);
        self.commit(frame);
    }

    fn write_frame(&mut self, slot_idx: u32, upload: AtlasUpload) -> FrameCommitMeta {
        let inst_bytes = bytemuck::cast_slice(self.runtime.instances.as_slice());
        let slot = usize::try_from(slot_idx).expect("slot index fits usize");
        let instance_count = self
            .writer
            .write_slot_instances(slot, inst_bytes)
            .expect("write slot instances");
        let atlas = &mut self.runtime.text.atlas;
        let atlas_height =
            u32::try_from(atlas.data.len() / ATLAS_SIZE as usize).expect("atlas height");
        let rows = match upload {
            AtlasUpload::Dirty => atlas.dirty.take(),
            AtlasUpload::Full => Some((0, atlas_height)),
        };
        let (y0, y1) = if let Some((y0, y1)) = rows {
            let y1 = y1.min(atlas_height);
            let start = y0 as usize * ATLAS_SIZE as usize;
            let end = y1 as usize * ATLAS_SIZE as usize;
            self.writer
                .write_slot_atlas_rows(slot, y0, y1, &atlas.data[start..end])
                .expect("write atlas rows");
            (y0, y1)
        } else {
            (0, 0)
        };
        FrameCommitMeta {
            slot_idx,
            frame_seq: self.next_seq,
            instance_count,
            atlas_dirty_y_start: y0,
            atlas_dirty_y_end: y1,
            atlas_width: ATLAS_SIZE,
            atlas_height,
            glass: self.glass,
            wants_next_frame: false,
        }
    }

    fn commit(&mut self, frame: FrameCommitMeta) {
        self.next_seq = self.next_seq.saturating_add(1);
        self.panel.commit_frame(
            frame.slot_idx,
            frame.frame_seq,
            frame.instance_count,
            frame.atlas_dirty_y_start,
            frame.atlas_dirty_y_end,
            frame.atlas_width,
            frame.atlas_height,
            frame.glass.blur_px,
            u32::from(frame.glass.opacity_u8),
            u32::from(frame.wants_next_frame),
        );
    }
}
