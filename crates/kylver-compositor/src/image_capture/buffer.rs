// SPDX-License-Identifier: MIT

use super::*;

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
        emit_dmabuf_constraints(state, session, allow_hdr);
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
    allow_hdr: bool,
) {
    if !state.capture_dmabuf_formats().is_empty()
        && let Some(dev_t) = state.capture_dmabuf_dev_t()
    {
        session.dmabuf_device(dev_t.to_ne_bytes().to_vec());
        for fmt in state.capture_dmabuf_formats() {
            if !allow_hdr && kylver_gpu::is_hdr_capture_dmabuf_fourcc(fmt.fourcc) {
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
    validate_dmabuf_format(state, dmabuf, allow_hdr)
}

fn validate_dmabuf_format(
    state: &KylverState,
    dmabuf: &Dmabuf,
    allow_hdr: bool,
) -> Result<(), &'static str> {
    let fmt = dmabuf.format();
    let fourcc = fmt.code as u32;
    if !allow_hdr && kylver_gpu::is_hdr_capture_dmabuf_fourcc(fourcc) {
        return Err("HDR DMA-BUF formats are not advertised for SDR capture outputs");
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
