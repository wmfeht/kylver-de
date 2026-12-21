// SPDX-License-Identifier: MIT

//! Validate shared-memory layouts before writing screencopy and image-copy rows.

use kylver_gpu::{CapturePixelFormat, MappedCaptureFrame};
use smithay::{
    reexports::wayland_server::protocol::{wl_buffer::WlBuffer, wl_shm},
    wayland::shm::{BufferData, with_buffer_contents_mut},
};

enum ShmRowConverter<'a> {
    Mapped {
        data: &'a [u8],
        padded_row: usize,
        src_is_bgra: bool,
    },
    Rgba {
        data: &'a [u8],
        row_bytes: usize,
    },
}

impl<'a> ShmRowConverter<'a> {
    fn needs_scratch(&self, dst_format: wl_shm::Format) -> bool {
        match *self {
            Self::Mapped { src_is_bgra, .. } => {
                mapped_row_mode(src_is_bgra, dst_format) != MappedRowMode::DirectCopy
            }
            Self::Rgba { .. } => dst_format != wl_shm::Format::Abgr8888,
        }
    }

    fn row_slice<'b>(
        &'b self,
        y: usize,
        row_bytes: usize,
        dst_format: wl_shm::Format,
        scratch: &'b mut [u8],
    ) -> &'b [u8]
    where
        'a: 'b,
    {
        match *self {
            Self::Mapped {
                data,
                padded_row,
                src_is_bgra,
            } => {
                let src_row = &data[y * padded_row..y * padded_row + row_bytes];
                convert_mapped_row(src_row, scratch, mapped_row_mode(src_is_bgra, dst_format))
            }
            Self::Rgba { data, row_bytes } => {
                let src_row = &data[y * row_bytes..(y + 1) * row_bytes];
                convert_row(src_row, scratch, dst_format)
            }
        }
    }
}

#[expect(
    unsafe_code,
    reason = "Smithay's wl_shm::with_buffer_contents_mut provides a raw *mut u8 pointer into client shared memory; raw copy_nonoverlapping avoids UB from aliasing &mut slices"
)]
fn copy_rows_to_shm(
    buffer: &WlBuffer,
    dims: (i32, i32),
    row_bytes: usize,
    converter: ShmRowConverter<'_>,
) -> Result<(), String> {
    let mut row_scratch = Vec::new();
    with_buffer_contents_mut(buffer, |ptr, pool_len, data| {
        let (offset, stride) = validate_layout(data, pool_len, dims, row_bytes)?;
        if converter.needs_scratch(data.format) {
            row_scratch.resize(row_bytes, 0);
        }
        for y in 0..dims.1 as usize {
            let row = converter.row_slice(y, row_bytes, data.format, &mut row_scratch);
            let dst_ptr = ptr.wrapping_add(offset + y * stride);
            // SAFETY: validate_layout establishes offset + y * stride + row_bytes <= pool_len.
            // `row` references either the immutable source buffer or `row_scratch`, both
            // disjoint from client-mapped shared memory.
            unsafe {
                std::ptr::copy_nonoverlapping(row.as_ptr(), dst_ptr, row_bytes);
            }
        }
        Ok(())
    })
    .map_err(|err| format!("wl_shm access error: {err:?}"))?
}

pub(crate) fn write_mapped_capture_to_shm(
    buffer: &WlBuffer,
    src: &MappedCaptureFrame<'_>,
) -> Result<(), String> {
    if src.pixel_format == CapturePixelFormat::Rgb10a2Raw {
        return Err("cannot write raw Rgb10a2 capture into 8-bit wl_shm buffer".to_owned());
    }
    let expected_w = i32::try_from(src.width).map_err(|_| "capture width overflow".to_owned())?;
    let expected_h = i32::try_from(src.height).map_err(|_| "capture height overflow".to_owned())?;
    let row_bytes = (src.width as usize)
        .checked_mul(4)
        .ok_or_else(|| "capture row bytes overflow".to_owned())?;
    let padded_row = src.padded_bytes_per_row as usize;
    if padded_row < row_bytes {
        return Err("mapped capture row pitch smaller than row bytes".to_owned());
    }
    let last_row_end = (src.height.saturating_sub(1) as usize)
        .checked_mul(padded_row)
        .and_then(|o| o.checked_add(row_bytes))
        .ok_or_else(|| "mapped capture byte size overflow".to_owned())?;
    if src.data.len() < last_row_end {
        return Err(format!(
            "mapped capture buffer too small: got {} bytes, need {last_row_end}",
            src.data.len()
        ));
    }

    copy_rows_to_shm(
        buffer,
        (expected_w, expected_h),
        row_bytes,
        ShmRowConverter::Mapped {
            data: src.data,
            padded_row,
            src_is_bgra: src.pixel_format == CapturePixelFormat::Bgra8ToRgba8Opaque,
        },
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MappedRowMode {
    DirectCopy,
    CopyForceOpaque,
    SwapRbForceOpaque,
}

fn mapped_row_mode(src_is_bgra: bool, dst_format: wl_shm::Format) -> MappedRowMode {
    let dst_is_bgra = matches!(
        dst_format,
        wl_shm::Format::Argb8888 | wl_shm::Format::Xrgb8888
    );
    let dst_ignores_alpha = matches!(
        dst_format,
        wl_shm::Format::Xrgb8888 | wl_shm::Format::Xbgr8888
    );
    if src_is_bgra == dst_is_bgra {
        if dst_ignores_alpha {
            MappedRowMode::DirectCopy
        } else {
            MappedRowMode::CopyForceOpaque
        }
    } else {
        MappedRowMode::SwapRbForceOpaque
    }
}

fn convert_mapped_row<'a>(
    src_row: &'a [u8],
    row_scratch: &'a mut [u8],
    mode: MappedRowMode,
) -> &'a [u8] {
    match mode {
        MappedRowMode::DirectCopy => src_row,
        MappedRowMode::CopyForceOpaque => {
            row_scratch.copy_from_slice(src_row);
            for px in row_scratch.as_chunks_mut::<4>().0 {
                px[3] = 0xff;
            }
            row_scratch
        }
        MappedRowMode::SwapRbForceOpaque => {
            for (&[c0, c1, c2, _], dst) in src_row
                .as_chunks::<4>()
                .0
                .iter()
                .zip(row_scratch.as_chunks_mut::<4>().0.iter_mut())
            {
                *dst = [c2, c1, c0, 0xff];
            }
            row_scratch
        }
    }
}

pub(crate) fn write_rgba_to_shm_argb8888(
    buffer: &WlBuffer,
    rgba: &[u8],
    width: u32,
    height: u32,
) -> Result<(), String> {
    let expected_w = i32::try_from(width).map_err(|_| "capture width overflow".to_owned())?;
    let expected_h = i32::try_from(height).map_err(|_| "capture height overflow".to_owned())?;

    let row_bytes = (width as usize)
        .checked_mul(4)
        .ok_or_else(|| "capture row bytes overflow".to_owned())?;
    let expected_rgba_len = row_bytes
        .checked_mul(height as usize)
        .ok_or_else(|| "capture byte size overflow".to_owned())?;
    if rgba.len() < expected_rgba_len {
        return Err(format!(
            "source RGBA slice too small: got {} bytes, need {expected_rgba_len}",
            rgba.len()
        ));
    }

    copy_rows_to_shm(
        buffer,
        (expected_w, expected_h),
        row_bytes,
        ShmRowConverter::Rgba {
            data: rgba,
            row_bytes,
        },
    )
}

fn validate_layout(
    data: BufferData,
    pool_len: usize,
    (expected_w, expected_h): (i32, i32),
    row_bytes: usize,
) -> Result<(usize, usize), String> {
    if data.width != expected_w || data.height != expected_h {
        return Err(format!(
            "buffer size {}x{} does not match capture {}x{}",
            data.width, data.height, expected_w, expected_h
        ));
    }
    let offset = usize::try_from(data.offset).map_err(|_| "negative shm offset".to_owned())?;
    let stride = usize::try_from(data.stride).map_err(|_| "negative shm stride".to_owned())?;
    if stride < row_bytes {
        return Err("shm buffer stride smaller than row bytes".to_owned());
    }
    let required = offset
        .checked_add(
            stride
                .checked_mul(expected_h as usize)
                .ok_or("shm size overflow")?,
        )
        .ok_or("shm end overflow")?;
    if required > pool_len {
        return Err("shm pool smaller than declared buffer geometry".to_owned());
    }

    Ok((offset, stride))
}

fn convert_row<'a>(
    src_row: &'a [u8],
    row_scratch: &'a mut [u8],
    format: wl_shm::Format,
) -> &'a [u8] {
    if format == wl_shm::Format::Abgr8888 {
        return src_row;
    }
    let is_xbgr = format == wl_shm::Format::Xbgr8888;
    let force_opaque = matches!(format, wl_shm::Format::Xrgb8888 | wl_shm::Format::Xbgr8888);
    for (&[r, g, b, a], dst) in src_row
        .as_chunks::<4>()
        .0
        .iter()
        .zip(row_scratch.as_chunks_mut::<4>().0.iter_mut())
    {
        *dst = if is_xbgr {
            [r, g, b, 0xff]
        } else {
            [b, g, r, if force_opaque { 0xff } else { a }]
        };
    }
    row_scratch
}

#[cfg(test)]
mod tests {
    use super::write_mapped_capture_to_shm;
    use kylver_gpu::{CapturePixelFormat, MappedCaptureFrame};
    use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
    use std::os::fd::AsFd;
    use wayland_client::{
        Connection, Dispatch, Proxy, QueueHandle,
        protocol::{wl_buffer, wl_registry, wl_shm, wl_shm_pool},
    };

    struct TestShmClient {
        shm: Option<wl_shm::WlShm>,
    }

    impl Dispatch<wl_registry::WlRegistry, ()> for TestShmClient {
        fn event(
            state: &mut Self,
            reg: &wl_registry::WlRegistry,
            ev: wl_registry::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = ev
                && interface == "wl_shm"
            {
                state.shm = Some(reg.bind(name, version.min(1), qh, ()));
            }
        }
    }

    impl Dispatch<wl_shm::WlShm, ()> for TestShmClient {
        fn event(
            _: &mut Self,
            _: &wl_shm::WlShm,
            _: wl_shm::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_shm_pool::WlShmPool, ()> for TestShmClient {
        fn event(
            _: &mut Self,
            _: &wl_shm_pool::WlShmPool,
            _: wl_shm_pool::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<wl_buffer::WlBuffer, ()> for TestShmClient {
        fn event(
            _: &mut Self,
            _: &wl_buffer::WlBuffer,
            _: wl_buffer::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    #[test]
    fn write_mapped_capture_to_shm_handles_direct_opaque_swap_and_rejects_pq10() {
        use crate::state::KylverState;
        use kylver_core::Size;
        use smithay::reexports::wayland_server::Display;
        use std::io::{Read, Seek, SeekFrom, Write};

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-shm-mapped-test".to_owned(),
            Size::new(64, 64),
            false,
            None,
            None,
            None,
        )
        .expect("state");

        let (s_sock, c_sock) = std::os::unix::net::UnixStream::pair().expect("socketpair");
        let server_client = display
            .handle()
            .insert_client(
                s_sock,
                std::sync::Arc::new(crate::state::ClientState::default()),
            )
            .expect("insert client");
        let conn = Connection::from_socket(c_sock).expect("conn");
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut cli = TestShmClient { shm: None };
        for _ in 0..3 {
            let _ = conn.flush();
            display.dispatch_clients(&mut state).expect("srv dispatch");
            display.flush_clients().expect("srv flush");
            if let Some(g) = conn.prepare_read() {
                let _ = g.read();
            }
            queue.dispatch_pending(&mut cli).expect("cli dispatch");
        }
        let shm = cli.shm.clone().expect("wl_shm");

        // 2x2 pixels with 256-byte padded rows.
        let mut mapped = vec![0xAA_u8; 512];
        mapped[0..8].copy_from_slice(&[10, 20, 30, 0x11, 40, 50, 60, 0x22]);
        mapped[256..264].copy_from_slice(&[70, 80, 90, 0x33, 100, 110, 120, 0x44]);

        let cases = [
            (
                CapturePixelFormat::Bgra8ToRgba8Opaque,
                wl_shm::Format::Xrgb8888,
                [10, 20, 30, 0x11],
                [70, 80, 90, 0x33],
            ),
            (
                CapturePixelFormat::Bgra8ToRgba8Opaque,
                wl_shm::Format::Argb8888,
                [10, 20, 30, 0xff],
                [70, 80, 90, 0xff],
            ),
            (
                CapturePixelFormat::Rgba8Opaque,
                wl_shm::Format::Argb8888,
                [30, 20, 10, 0xff],
                [90, 80, 70, 0xff],
            ),
            (
                CapturePixelFormat::Rgba8Opaque,
                wl_shm::Format::Abgr8888,
                [10, 20, 30, 0xff],
                [70, 80, 90, 0xff],
            ),
        ];

        for (idx, (src_fmt, dst_fmt, expect_r0, expect_r1)) in cases.into_iter().enumerate() {
            let mut file = tempfile::tempfile().expect("tmp");
            file.write_all(&[0_u8; 16]).expect("zero");
            let pool = shm.create_pool(file.as_fd(), 16, &qh, ());
            let cbuf = pool.create_buffer(0, 2, 2, 8, dst_fmt, &qh, ());
            let _ = conn.flush();
            display.dispatch_clients(&mut state).expect("srv dispatch");
            let obj_id = cbuf.id();
            let sbuf = server_client
                .object_from_protocol_id::<WlBuffer>(&display.handle(), obj_id.protocol_id())
                .expect("server buffer");
            let frame = MappedCaptureFrame {
                generation: idx as u64 + 1,
                width: 2,
                height: 2,
                padded_bytes_per_row: 256,
                pixel_format: src_fmt,
                data: &mapped,
            };
            write_mapped_capture_to_shm(&sbuf, &frame).expect("write mapped");
            let mut out = [0_u8; 16];
            file.seek(SeekFrom::Start(0)).expect("seek");
            file.read_exact(&mut out).expect("read");
            assert_eq!(&out[0..4], &expect_r0, "case {idx} row 0");
            assert_eq!(&out[8..12], &expect_r1, "case {idx} row 1");
            if idx == 0 {
                let pq10 = MappedCaptureFrame {
                    pixel_format: CapturePixelFormat::Rgb10a2Raw,
                    ..frame
                };
                assert!(write_mapped_capture_to_shm(&sbuf, &pq10).is_err());
            }
            cbuf.destroy();
            pool.destroy();
        }
    }
}
