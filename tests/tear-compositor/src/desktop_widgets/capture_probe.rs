// SPDX-License-Identifier: MIT

use std::os::fd::AsFd;
use std::sync::Arc;

use kylver_compositor::backend::scene::{StageBRenderOptions, StageBSceneHost};
use kylver_compositor::shell_protocol::{DESKTOP_MANAGER_VERSION, DESKTOP_PANEL_VERSION};
use kylver_compositor::state::{ClientState, KylverState};
use kylver_core::Size;
use kylver_gpu::{MemfdPanelHost, VulkanHostContext, wgpu};
use kylver_protocol::desktop_widgets::{WireRect, encode_scene_revision};
use kylver_protocol::shm_ring::{RingLayout, RingRegionSpec, ShmRingWriter};
use kylver_protocol::wayland::client::{
    kylver_shell_manager_v1::{
        self, KylverShellManagerV1, PanelLayer as ClientLayer, PanelRole as ClientRole,
    },
    kylver_shell_panel_v1::{self, KylverShellPanelV1},
};
use smithay::reexports::wayland_server::{Display, DisplayHandle};
use wayland_client::protocol::{wl_compositor, wl_registry, wl_surface};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop};

use super::default_widget_rev;

const PANEL_KEY: &str = "private-desktop-cap";

#[derive(Default)]
struct CaptureTestClient {
    compositor: Option<wl_compositor::WlCompositor>,
    manager: Option<KylverShellManagerV1>,
}

macro_rules! noop_dispatch {
    ($proxy:ty, $ev:ty) => {
        impl Dispatch<$proxy, ()> for CaptureTestClient {
            fn event(
                _: &mut Self,
                _: &$proxy,
                _: $ev,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
    };
}

fn on_registry(
    state: &mut CaptureTestClient,
    reg: &wl_registry::WlRegistry,
    event: wl_registry::Event,
    qh: &QueueHandle<CaptureTestClient>,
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
            state.manager = Some(reg.bind(name, version.min(DESKTOP_MANAGER_VERSION), qh, ()));
        }
        _ => {}
    }
}

macro_rules! registry_dispatch {
    () => {
        impl Dispatch<wl_registry::WlRegistry, ()> for CaptureTestClient {
            fn event(
                state: &mut Self,
                reg: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                on_registry(state, reg, event, qh);
            }
        }
    };
}

registry_dispatch!();

delegate_noop!(CaptureTestClient: ignore wl_compositor::WlCompositor);
delegate_noop!(CaptureTestClient: ignore wl_surface::WlSurface);
noop_dispatch!(KylverShellManagerV1, kylver_shell_manager_v1::Event);
noop_dispatch!(KylverShellPanelV1, kylver_shell_panel_v1::Event);

struct MountedCapturePanel {
    conn: Connection,
    queue: EventQueue<CaptureTestClient>,
    client: CaptureTestClient,
    panel: Option<KylverShellPanelV1>,
    surface: Option<wl_surface::WlSurface>,
}

impl MountedCapturePanel {
    fn pump(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
        for _ in 0..4 {
            let _ = self.conn.flush();
            let _ = display.dispatch_clients(state);
            let _ = display.flush_clients();
            if let Some(guard) = self.conn.prepare_read() {
                let _ = guard.read();
            }
            let _ = self.queue.dispatch_pending(&mut self.client);
        }
    }
}

fn connect_client(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> Result<MountedCapturePanel, (String, String)> {
    let (srv, cli) = rustix::net::socketpair(
        rustix::net::AddressFamily::UNIX,
        rustix::net::SocketType::STREAM,
        rustix::net::SocketFlags::CLOEXEC,
        None,
    )
    .map_err(|e| ("cap-sock".to_owned(), e.to_string()))?;
    let _sc = display
        .handle()
        .insert_client(
            std::os::unix::net::UnixStream::from(srv),
            Arc::new(ClientState::trusted_shell()),
        )
        .map_err(|e| ("cap-insert".to_owned(), e.to_string()))?;
    let conn = Connection::from_socket(std::os::unix::net::UnixStream::from(cli))
        .map_err(|e| ("cap-conn".to_owned(), e.to_string()))?;
    let queue = conn.new_event_queue::<CaptureTestClient>();
    let _reg = conn.display().get_registry(&queue.handle(), ());
    let mut mounted = MountedCapturePanel {
        conn,
        queue,
        client: CaptureTestClient::default(),
        panel: None,
        surface: None,
    };
    mounted.pump(display, state);
    Ok(mounted)
}

fn commit_private_scene(panel: &KylverShellPanelV1) -> Result<(), (String, String)> {
    let layout = RingLayout::from_region_spec(RingRegionSpec {
        max_instances: 16,
        atlas_width: 64,
        atlas_max_height: 64,
        image_region_bytes: 0,
        desktop_region_bytes: 16_384,
    })
    .map_err(|e| ("cap-ring-layout".to_owned(), e.to_string()))?;
    let writer = ShmRingWriter::create("tear-cap-private-ring", layout)
        .map_err(|e| ("cap-ring-create".to_owned(), e.to_string()))?;
    let fd = writer
        .try_clone_fd()
        .map_err(|e| ("cap-ring-fd".to_owned(), e.to_string()))?;
    panel.attach_ring(fd.as_fd(), writer.byte_size_u32());
    let rect = WireRect::new(10.0, 10.0, 100.0, 100.0);
    let payload = encode_scene_revision(&default_widget_rev(1, rect, true))
        .map_err(|e| ("cap-encode".to_owned(), e.to_string()))?;
    writer
        .write_slot_desktop_payload(0, 0, &payload)
        .map_err(|e| ("cap-write".to_owned(), e.to_string()))?;
    panel.commit_desktop_scene(0, 1, 1, 1, 1, 0, payload.len() as u32, 0, 0, 0, 64, 64);
    Ok(())
}

fn mount_private_desktop_panel(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> Result<MountedCapturePanel, (String, String)> {
    let mut mounted = connect_client(display, state)?;
    let qh = mounted.queue.handle();
    let comp = mounted
        .client
        .compositor
        .clone()
        .ok_or_else(|| ("cap-comp".to_owned(), "missing wl_compositor".to_owned()))?;
    let mgr = mounted
        .client
        .manager
        .clone()
        .ok_or_else(|| ("cap-mgr".to_owned(), "missing manager".to_owned()))?;
    let surface = comp.create_surface(&qh, ());
    let panel = mgr.create_panel(
        &surface,
        None,
        ClientRole::Desktop,
        ClientLayer::Bottom,
        PANEL_KEY.to_owned(),
        &qh,
        (),
    );
    panel.set_geometry(0, 0, 320, 240);
    panel.set_visible(1);
    commit_private_scene(&panel)?;
    mounted.surface = Some(surface);
    mounted.panel = Some(panel);
    mounted.pump(display, state);
    Ok(mounted)
}

struct DesktopCaptureSnap {
    has_private: bool,
    visibility_key: Option<(u64, u32, u32, bool)>,
    needs_render: bool,
}

fn snapshot_desktop_state(state: &KylverState) -> Result<DesktopCaptureSnap, (String, String)> {
    let rec = state
        .shell
        .panels()
        .find(|p| p.panel_key == PANEL_KEY)
        .ok_or_else(|| {
            (
                "cap-panel-missing".to_owned(),
                "desktop panel missing".to_owned(),
            )
        })?;
    let d = rec.desktop.as_ref().ok_or_else(|| {
        (
            "cap-desktop-missing".to_owned(),
            "desktop state missing".to_owned(),
        )
    })?;
    Ok(DesktopCaptureSnap {
        has_private: d.has_private_widgets(),
        visibility_key: d.last_visibility_key,
        needs_render: d.needs_render,
    })
}

fn create_target_texture(ctx: &VulkanHostContext) -> (wgpu::Texture, wgpu::TextureView) {
    let tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("tear-desktop-cap-target"),
        size: wgpu::Extent3d {
            width: 320,
            height: 240,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    (tex, view)
}

pub fn check_capture_skips_private() -> Result<(), (String, String)> {
    let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
        return Ok(());
    };
    let _ = DESKTOP_PANEL_VERSION;
    let mut display: Display<KylverState> =
        Display::new().map_err(|e| ("cap-display".to_owned(), e.to_string()))?;
    let dh: DisplayHandle = display.handle();
    let mut state = KylverState::new(
        dh,
        "tear-desktop-capture".to_owned(),
        Size::new(320, 240),
        false,
        None,
        None,
        None,
    )
    .map_err(|e| ("cap-state".to_owned(), e.to_string()))?;

    let _mounted = mount_private_desktop_panel(&mut display, &mut state)?;
    let before = snapshot_desktop_state(&state)?;
    if !before.has_private {
        return Err((
            "cap-panel-private-flag".to_owned(),
            "mounted panel must have WIDGET_FLAG_PRIVATE".to_owned(),
        ));
    }
    let mut scene =
        StageBSceneHost::new(&ctx).map_err(|e| ("cap-scene".to_owned(), e.to_string()))?;
    let (tex, view) = create_target_texture(&ctx);
    let mut panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let opts = StageBRenderOptions {
        include_cursor: false,
        exclude_capture_ui: true,
        only_window: None,
        target_source_key: None,
    };
    scene
        .render_frame_into_view(
            &mut state,
            &mut panel_host,
            &view,
            Some(&tex),
            wgpu::TextureFormat::Rgba8Unorm,
            (320, 240),
            opts,
        )
        .map_err(|e| ("cap-render".to_owned(), e.to_string()))?;
    let after = snapshot_desktop_state(&state)?;
    if after.visibility_key != before.visibility_key || after.needs_render != before.needs_render {
        return Err((
            "capture-preserves-live-visibility".to_owned(),
            format!(
                "capture mutated live state: vis {:?}->{:?}, needs {}->{}",
                before.visibility_key,
                after.visibility_key,
                before.needs_render,
                after.needs_render
            ),
        ));
    }
    Ok(())
}
