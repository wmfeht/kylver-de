// SPDX-License-Identifier: MIT

use super::*;

pub(super) const fn is_even_capture_size(size: (u32, u32)) -> bool {
    size.0 > 0 && size.1 > 0 && size.0.is_multiple_of(2) && size.1.is_multiple_of(2)
}

pub(super) fn emit_session_constraints(
    state: &KylverState,
    session: &ExtImageCopyCaptureSessionV1,
    size: (u32, u32),
    advertise_dmabuf: bool,
    allow_hdr: bool,
) {
    session.buffer_size(size.0.max(1), size.1.max(1));
    for fmt in SUPPORTED_SHM_FORMATS {
        session.shm_format(fmt);
    }
    if advertise_dmabuf {
        emit_dmabuf_constraints(state, session, size, allow_hdr);
    }
    session.done();
}

fn encode_modifiers(modifiers: &[u64]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(std::mem::size_of_val(modifiers));
    for &modifier in modifiers {
        bytes.extend_from_slice(&modifier.to_ne_bytes());
    }
    bytes
}

fn emit_dmabuf_constraints(
    state: &KylverState,
    session: &ExtImageCopyCaptureSessionV1,
    size: (u32, u32),
    allow_hdr: bool,
) {
    let allow_planar = is_even_capture_size(size);
    if !state.capture_dmabuf_formats().is_empty()
        && let Some(dev_t) = state.capture_dmabuf_dev_t()
    {
        session.dmabuf_device(dev_t.to_ne_bytes().to_vec());
        for fmt in state.capture_dmabuf_formats() {
            if !allow_hdr && kylver_gpu::is_hdr_capture_dmabuf_fourcc(fmt.fourcc) {
                continue;
            }
            if !allow_planar && kylver_gpu::is_planar_capture_fourcc(fmt.fourcc) {
                continue;
            }
            session.dmabuf_format(fmt.fourcc, encode_modifiers(&fmt.modifiers));
        }
    }
}

pub(super) fn validate_frame_buffer(
    state: &KylverState,
    buffer: &WlBuffer,
    expected_size: (u32, u32),
    allow_dmabuf: bool,
    allow_hdr: bool,
) -> Result<(), &'static str> {
    if !buffer.is_alive() {
        return Err("attached wl_buffer is no longer alive");
    }

    if let Ok(dmabuf) = get_dmabuf(buffer) {
        if !allow_dmabuf {
            return Err("DMA-BUF buffers are not advertised for this capture session");
        }
        return validate_dmabuf_constraints(state, dmabuf, expected_size, allow_hdr);
    }

    validate_shm_constraints(buffer, expected_size)
}

fn validate_shm_constraints(
    buffer: &WlBuffer,
    expected_size: (u32, u32),
) -> Result<(), &'static str> {
    let expected_w = i32::try_from(expected_size.0).map_err(|_| "expected width overflow")?;
    let expected_h = i32::try_from(expected_size.1).map_err(|_| "expected height overflow")?;
    let row_bytes = (expected_size.0 as usize)
        .checked_mul(4)
        .ok_or("shm row bytes overflow")?;

    let check = with_buffer_contents(buffer, |_, pool_len, data| {
        if !SUPPORTED_SHM_FORMATS.contains(&data.format) {
            return Err("unsupported wl_shm format");
        }
        if data.width != expected_w || data.height != expected_h {
            return Err("wl_shm buffer dimensions mismatch");
        }
        let offset = usize::try_from(data.offset).map_err(|_| "negative wl_shm offset")?;
        let stride = usize::try_from(data.stride).map_err(|_| "negative wl_shm stride")?;
        if stride < row_bytes {
            return Err("wl_shm stride smaller than row bytes");
        }
        let required = shm_end_offset(offset, stride, expected_size.1)?;
        if required > pool_len {
            return Err("wl_shm pool smaller than declared buffer geometry");
        }
        Ok(())
    });

    match check {
        Ok(res) => res,
        Err(_) => Err("buffer is neither a valid wl_shm buffer nor a supported DMA-BUF"),
    }
}

fn shm_end_offset(offset: usize, stride: usize, height: u32) -> Result<usize, &'static str> {
    let bytes = stride
        .checked_mul(height as usize)
        .ok_or("wl_shm size overflow")?;
    offset
        .checked_add(bytes)
        .ok_or("wl_shm end offset overflow")
}

fn dmabuf_size(dmabuf: &Dmabuf) -> Result<(u32, u32), &'static str> {
    let width = u32::try_from(dmabuf.size().w).map_err(|_| "negative DMA-BUF width")?;
    let height = u32::try_from(dmabuf.size().h).map_err(|_| "negative DMA-BUF height")?;
    Ok((width, height))
}

pub(super) fn validate_dmabuf_constraints(
    state: &KylverState,
    dmabuf: &Dmabuf,
    expected_size: (u32, u32),
    allow_hdr: bool,
) -> Result<(), &'static str> {
    if state.capture_dmabuf_formats().is_empty() || state.capture_dmabuf_dev_t().is_none() {
        return Err("DMA-BUF capture is not available");
    }
    if !screencopy_dmabuf_flags_supported(dmabuf) {
        return Err("unsupported Y_INVERT DMA-BUF flag");
    }
    if dmabuf_size(dmabuf)? != expected_size {
        return Err("DMA-BUF dimensions mismatch");
    }
    let num_planes = dmabuf.num_planes();
    if num_planes == 0 || num_planes > MAX_DMABUF_PLANES {
        return Err("unsupported DMA-BUF plane count");
    }
    validate_dmabuf_format(state, dmabuf, expected_size, allow_hdr)
}

fn validate_dmabuf_format(
    state: &KylverState,
    dmabuf: &Dmabuf,
    expected_size: (u32, u32),
    allow_hdr: bool,
) -> Result<(), &'static str> {
    let fmt = dmabuf.format();
    let fourcc = fmt.code as u32;
    if !allow_hdr && kylver_gpu::is_hdr_capture_dmabuf_fourcc(fourcc) {
        return Err("HDR DMA-BUF formats are not advertised for SDR capture outputs");
    }
    if kylver_gpu::is_planar_capture_fourcc(fourcc) {
        if !is_even_capture_size(expected_size) {
            return Err("planar DMA-BUF formats require even capture dimensions");
        }
        if dmabuf.num_planes() > 2 {
            return Err("planar DMA-BUF requires 1 or 2 planes");
        }
    }
    let modifier = u64::from(fmt.modifier);
    let supported = state.capture_dmabuf_formats().iter().any(|entry| {
        entry.fourcc == fourcc
            && (entry.modifiers.is_empty() || entry.modifiers.contains(&modifier))
    });
    if !supported {
        return Err("unsupported DMA-BUF fourcc or modifier");
    }
    Ok(())
}

pub(super) const fn is_valid_buffer_damage(x: i32, y: i32, width: i32, height: i32) -> bool {
    x >= 0
        && y >= 0
        && width > 0
        && height > 0
        && x.checked_add(width).is_some()
        && y.checked_add(height).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs::File,
        io::{Read, Seek, SeekFrom},
        os::{fd::AsFd, unix::net::UnixStream},
        sync::Arc,
    };

    use kylver_gpu::{
        CaptureFormatModifier, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_NV12, DRM_FORMAT_P010,
        DRM_FORMAT_XRGB8888, DrmFormatModifier, P010StorageKind,
    };
    use smithay::{
        backend::allocator::{Fourcc, Modifier, dmabuf::DmabufFlags},
        reexports::wayland_server::{Display, backend::ClientData},
    };
    use wayland_client::{
        Connection, Dispatch, DispatchError, QueueHandle,
        backend::WaylandError,
        delegate_noop,
        protocol::{wl_buffer, wl_registry},
    };
    use wayland_protocols::wp::linux_dmabuf::zv1::client::{
        zwp_linux_buffer_params_v1::{self, ZwpLinuxBufferParamsV1},
        zwp_linux_dmabuf_feedback_v1::{self, ZwpLinuxDmabufFeedbackV1},
        zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
    };

    #[derive(Debug, Default)]
    struct TestClientData;
    impl ClientData for TestClientData {}

    #[derive(Default)]
    struct DmabufTestClient {
        dmabuf: Option<ZwpLinuxDmabufV1>,
        feedback_table_fd: Option<File>,
        feedback_table_size: usize,
        feedback_done: bool,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for DmabufTestClient {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            (): &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
                && interface == "zwp_linux_dmabuf_v1"
            {
                state.dmabuf = Some(registry.bind(name, version.min(5), qh, ()));
            }
        }
    }

    impl Dispatch<ZwpLinuxDmabufFeedbackV1, ()> for DmabufTestClient {
        fn event(
            state: &mut Self,
            _: &ZwpLinuxDmabufFeedbackV1,
            event: zwp_linux_dmabuf_feedback_v1::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                zwp_linux_dmabuf_feedback_v1::Event::FormatTable { fd, size } => {
                    state.feedback_table_fd = Some(File::from(fd));
                    state.feedback_table_size = size as usize;
                }
                zwp_linux_dmabuf_feedback_v1::Event::Done => state.feedback_done = true,
                _ => {}
            }
        }
    }

    delegate_noop!(DmabufTestClient: ignore ZwpLinuxDmabufV1);
    delegate_noop!(DmabufTestClient: ignore ZwpLinuxBufferParamsV1);
    delegate_noop!(DmabufTestClient: ignore wl_buffer::WlBuffer);

    fn pump_dmabuf(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        conn: &Connection,
        queue: &mut wayland_client::EventQueue<DmabufTestClient>,
        client_state: &mut DmabufTestClient,
    ) -> Option<WaylandError> {
        for _ in 0..6 {
            let _ = conn.flush();
            let _ = display.dispatch_clients(state);
            let _ = display.flush_clients();
            if let Some(guard) = queue.prepare_read()
                && let Err(err) = guard.read()
                && let WaylandError::Protocol(_) = err
            {
                return Some(err);
            }
            if let Err(err) = queue.dispatch_pending(client_state) {
                return match err {
                    DispatchError::Backend(backend_err) => Some(backend_err),
                    DispatchError::BadMessage {
                        interface,
                        sender_id,
                        opcode,
                    } => panic!("bad message {interface}#{sender_id} opcode {opcode}"),
                };
            }
        }
        None
    }

    fn read_feedback_fourccs(client: &mut DmabufTestClient) -> Vec<u32> {
        let file = client
            .feedback_table_fd
            .as_mut()
            .expect("format table fd received");
        file.seek(SeekFrom::Start(0)).expect("seek table start");
        let mut bytes = vec![0_u8; client.feedback_table_size];
        file.read_exact(&mut bytes).expect("read format table");
        bytes
            .as_chunks::<16>()
            .0
            .iter()
            .map(|entry| u32::from_ne_bytes([entry[0], entry[1], entry[2], entry[3]]))
            .collect()
    }

    fn create_two_plane_immed(
        dmabuf: &ZwpLinuxDmabufV1,
        qh: &QueueHandle<DmabufTestClient>,
        fourcc: u32,
        modifier: u64,
        (width, height): (u32, u32),
        luma_bps: u32,
    ) -> wl_buffer::WlBuffer {
        let y_stride = width * luma_bps;
        let y_size = u64::from(y_stride) * u64::from(height);
        let uv_size = u64::from(y_stride) * u64::from(height / 2);
        let y_file = tempfile::tempfile().expect("y plane temp file");
        y_file.set_len(y_size).expect("size y plane");
        let uv_file = tempfile::tempfile().expect("uv plane temp file");
        uv_file.set_len(uv_size).expect("size uv plane");

        let mod_hi = (modifier >> 32) as u32;
        let mod_lo = modifier as u32;
        let params = dmabuf.create_params(qh, ());
        params.add(y_file.as_fd(), 0, 0, y_stride, mod_hi, mod_lo);
        params.add(uv_file.as_fd(), 1, 0, y_stride, mod_hi, mod_lo);
        let buf = params.create_immed(
            i32::try_from(width).expect("width i32"),
            i32::try_from(height).expect("height i32"),
            fourcc,
            zwp_linux_buffer_params_v1::Flags::empty(),
            qh,
            (),
        );
        params.destroy();
        buf
    }

    fn make_test_state() -> (Display<KylverState>, KylverState) {
        let display: Display<KylverState> = Display::new().expect("Display::new");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-planar-dmabuf-test".to_owned(),
            kylver_core::Size::new(128, 128),
            true,
            None,
            None,
            None,
        )
        .expect("KylverState::new");
        state.headless_mode = true;
        let render_mods = [DrmFormatModifier {
            fourcc: DRM_FORMAT_XRGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: true,
        }];
        let capture_mods = [
            CaptureFormatModifier {
                fourcc: DRM_FORMAT_XRGB8888,
                modifier: DRM_FORMAT_MOD_LINEAR,
                sampleable: true,
                renderable: true,
                storage_writable: true,
                p010_storage_kind: None,
            },
            CaptureFormatModifier {
                fourcc: DRM_FORMAT_NV12,
                modifier: DRM_FORMAT_MOD_LINEAR,
                sampleable: false,
                renderable: false,
                storage_writable: true,
                p010_storage_kind: None,
            },
            CaptureFormatModifier {
                fourcc: DRM_FORMAT_P010,
                modifier: DRM_FORMAT_MOD_LINEAR,
                sampleable: false,
                renderable: false,
                storage_writable: true,
                p010_storage_kind: Some(P010StorageKind::Uint16),
            },
        ];
        assert!(state.init_dmabuf_from_vulkan_with_capture(
            &render_mods,
            &capture_mods,
            None,
            Some(0xe280),
        ));
        (display, state)
    }

    #[test]
    fn smithay_create_immed_accepts_planar_nv12_and_p010_without_polluting_default_feedback() {
        let (mut display, mut state) = make_test_state();
        assert!(!state.default_dmabuf_fourccs().contains(&DRM_FORMAT_NV12));
        assert!(!state.default_dmabuf_fourccs().contains(&DRM_FORMAT_P010));

        let (server_sock, client_sock) = UnixStream::pair().expect("UnixStream::pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(TestClientData))
            .expect("insert_client");
        let conn = Connection::from_socket(client_sock).expect("Connection::from_socket");
        let mut queue = conn.new_event_queue::<DmabufTestClient>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut client = DmabufTestClient::default();

        assert!(pump_dmabuf(&mut display, &mut state, &conn, &mut queue, &mut client).is_none());
        let dmabuf = client.dmabuf.clone().expect("zwp_linux_dmabuf_v1 bound");
        let _fb = dmabuf.get_default_feedback(&qh, ());
        assert!(pump_dmabuf(&mut display, &mut state, &conn, &mut queue, &mut client).is_none());
        assert!(client.feedback_done);
        let feedback_fourccs = read_feedback_fourccs(&mut client);
        assert!(feedback_fourccs.contains(&DRM_FORMAT_XRGB8888));
        assert!(!feedback_fourccs.contains(&DRM_FORMAT_NV12));
        assert!(!feedback_fourccs.contains(&DRM_FORMAT_P010));

        let nv12_buf = create_two_plane_immed(
            &dmabuf,
            &qh,
            DRM_FORMAT_NV12,
            DRM_FORMAT_MOD_LINEAR,
            (64, 64),
            1,
        );
        let p010_buf = create_two_plane_immed(
            &dmabuf,
            &qh,
            DRM_FORMAT_P010,
            DRM_FORMAT_MOD_LINEAR,
            (64, 64),
            2,
        );
        assert!(pump_dmabuf(&mut display, &mut state, &conn, &mut queue, &mut client).is_none());
        nv12_buf.destroy();
        p010_buf.destroy();

        let bad_buf = create_two_plane_immed(
            &dmabuf,
            &qh,
            DRM_FORMAT_XRGB8888,
            0xdead_beef_u64,
            (64, 64),
            4,
        );
        let err = pump_dmabuf(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            matches!(err, Some(WaylandError::Protocol(_))),
            "unadvertised modifier must be rejected by dmabuf_imported: {err:?}"
        );
        bad_buf.destroy();
    }

    #[test]
    fn planar_dmabuf_validation_gates_odd_dimensions_and_hdr_mode() {
        let (_display, state) = make_test_state();
        let make_planar = |fourcc: u32, (w, h): (u32, u32), luma_bps: u32| {
            let y_stride = w * luma_bps;
            let y_file = tempfile::tempfile().expect("y file");
            y_file
                .set_len(u64::from(y_stride) * u64::from(h))
                .expect("size y");
            let uv_file = tempfile::tempfile().expect("uv file");
            uv_file
                .set_len(u64::from(y_stride) * u64::from(h.div_ceil(2)))
                .expect("size uv");
            let mut builder = Dmabuf::builder(
                (i32::try_from(w).expect("w"), i32::try_from(h).expect("h")),
                Fourcc::try_from(fourcc).expect("fourcc"),
                Modifier::Linear,
                DmabufFlags::empty(),
            );
            assert!(builder.add_plane(y_file.into(), 0, 0, y_stride));
            assert!(builder.add_plane(uv_file.into(), 1, 0, y_stride));
            builder.build().expect("build planar dmabuf")
        };

        let nv12_even = make_planar(DRM_FORMAT_NV12, (64, 64), 1);
        let nv12_odd = make_planar(DRM_FORMAT_NV12, (63, 64), 1);
        let p010_even = make_planar(DRM_FORMAT_P010, (64, 64), 2);
        let p010_odd = make_planar(DRM_FORMAT_P010, (64, 63), 2);

        assert!(validate_dmabuf_constraints(&state, &nv12_even, (64, 64), false).is_ok());
        assert!(validate_dmabuf_constraints(&state, &nv12_even, (64, 64), true).is_ok());
        assert!(validate_dmabuf_constraints(&state, &nv12_odd, (63, 64), false).is_err());
        assert!(validate_dmabuf_constraints(&state, &p010_even, (64, 64), false).is_err());
        assert!(validate_dmabuf_constraints(&state, &p010_even, (64, 64), true).is_ok());
        assert!(validate_dmabuf_constraints(&state, &p010_odd, (64, 63), true).is_err());
    }
}
