// SPDX-License-Identifier: MIT

//! Validate shared-memory layouts before writing screencopy and image-copy rows.

use smithay::{
    reexports::wayland_server::protocol::{wl_buffer::WlBuffer, wl_shm},
    wayland::shm::{BufferData, with_buffer_contents_mut},
};

/// Copies top-down RGBA8 bytes into a client `wl_shm` buffer formatted as `wl_shm::Format::Argb8888`
/// (little-endian `[B, G, R, A]`) without creating an aliased `&mut [u8]` slice into client-shared
/// memory.
#[expect(
    unsafe_code,
    reason = "Smithay's wl_shm::with_buffer_contents_mut provides a raw *mut u8 pointer into client shared memory; raw copy_nonoverlapping avoids UB from aliasing &mut slices"
)]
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

    let mut row_scratch = vec![0_u8; row_bytes];
    with_buffer_contents_mut(buffer, |ptr, pool_len, data| {
        let (offset, stride) =
            validate_layout(data, pool_len, (expected_w, expected_h), row_bytes)?;
        for y in 0..height as usize {
            let src_row = &rgba[y * row_bytes..(y + 1) * row_bytes];
            let dst_offset = offset + y * stride;
            let dst_ptr = ptr.wrapping_add(dst_offset);
            let row = convert_row(src_row, &mut row_scratch, data.format);
            // SAFETY: validate_layout establishes dst_offset + row_bytes <= pool_len.
            // Both possible sources are disjoint Rust slices; the raw destination avoids
            // creating an aliased &mut [u8] over client-mapped shared memory.
            unsafe {
                std::ptr::copy_nonoverlapping(row.as_ptr(), dst_ptr, row_bytes);
            }
        }
        Ok(())
    })
    .map_err(|err| format!("wl_shm access error: {err:?}"))?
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
