// SPDX-License-Identifier: MIT

//! Opaque fullscreen DMA-BUF candidate and matching output plane.

use std::{fs::File, os::fd::AsFd};

use kylver_core::Size;
use kylver_gpu::{
    DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XRGB8888, DirectScanoutDecision, DirectScanoutStats,
    DrmFormatModifier, OutputScanoutCaps, OutputTransform, ScanoutFormatModifier, TearingPolicy,
};
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_buffer_params_v1::{
    Flags as DmabufFlags, ZwpLinuxBufferParamsV1,
};

use super::clients::{App, Client, Server, Window};

pub(super) fn advertise(server: &mut Server) {
    let advertised = server.state.init_dmabuf_from_vulkan(
        &[DrmFormatModifier {
            fourcc: DRM_FORMAT_XRGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: true,
        }],
        None,
        None,
    );
    assert!(advertised, "zwp_linux_dmabuf_v1 must advertise XRGB8888");
}

pub(super) struct FullscreenGame {
    _buffer: WlBuffer,
    _params: ZwpLinuxBufferParamsV1,
    _file: File,
    _window: Window,
}

pub(super) fn fullscreen_game(server: &mut Server, app: &mut Client<App>) -> FullscreenGame {
    let (width, height) = server.size;
    let dmabuf = app
        .events
        .dmabuf
        .as_ref()
        .expect("client must bind zwp_linux_dmabuf_v1")
        .clone();
    let qh = app.queue.handle();
    let window = app.window(server, "Fullscreen Game");
    window.toplevel.set_fullscreen(None);
    app.pump(server);

    let file = tempfile::tempfile().expect("dmabuf backing fd");
    file.set_len(u64::from(width) * u64::from(height) * 4)
        .expect("resize dmabuf file");
    let params = dmabuf.create_params(&qh, ());
    params.add(file.as_fd(), 0, 0, width * 4, 0, 0);
    let buffer = params.create_immed(
        width as i32,
        height as i32,
        DRM_FORMAT_XRGB8888,
        DmabufFlags::empty(),
        &qh,
        (),
    );
    window.surface.attach(Some(&buffer), 0, 0);
    window.surface.commit();
    app.pump(server);
    server.settle_springs();
    FullscreenGame {
        _buffer: buffer,
        _params: params,
        _file: file,
        _window: window,
    }
}

pub(super) fn expected_candidate(server: &Server) -> DirectScanoutDecision {
    let window_id = server.state.core.window_order()[0];
    let buffer_id = server.buffer_id(
        &server.surface(window_id),
        "attached dmabuf wl_buffer",
        "KylverState must track committed DMA-BUF ClientBufferId",
    );
    DirectScanoutDecision::DirectScanout {
        window_id,
        buffer_id: buffer_id.0,
        format: ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
        allow_async_flip: false,
    }
}

pub(super) fn caps((width, height): (u32, u32)) -> OutputScanoutCaps {
    OutputScanoutCaps {
        output_size: Size::new(width as i32, height as i32),
        scale: 1.0,
        transform: OutputTransform::Normal,
        primary_plane_formats: vec![ScanoutFormatModifier::new(
            DRM_FORMAT_XRGB8888,
            DRM_FORMAT_MOD_LINEAR,
        )],
        supports_explicit_sync: true,
        has_hardware_cursor: true,
        has_ctm_color_override: false,
        supports_async_flip: false,
        tearing_policy: TearingPolicy::Off,
        hdr_enabled: false,
        output_transfer: kylver_gpu::ScanoutTransfer::Sdr,
        output_primaries: kylver_gpu::ScanoutPrimaries::Rec709,
        has_output_hdr_shader_override: false,
    }
}

#[track_caller]
pub(super) fn assert_counts(stats: &DirectScanoutStats, total: u64, direct: u64, composite: u64) {
    assert_eq!(stats.total_frames, total);
    assert_eq!(stats.scanout_frames, direct);
    assert_eq!(stats.composite_frames, composite);
}
