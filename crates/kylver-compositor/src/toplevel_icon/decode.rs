// SPDX-License-Identifier: MIT

use std::sync::Arc;

use smithay::{
    reexports::wayland_server::protocol::{wl_buffer::WlBuffer, wl_shm},
    wayland::shm::{BufferAccessError, BufferData, with_buffer_contents},
};

pub const MAX_TOPLEVEL_ICON_DIMENSION: u32 = 4096;
pub const MAX_STORED_ICON_DIMENSION: u32 = 256;
pub const MAX_ICON_SCALE: i32 = 16;

// Caps per-axis samples when downscaling very large buffers (>1024px) so
// ingest stays bounded on sparse wl_shm pools while keeping an exact box
// filter for icons up to 1024x1024.
const MAX_DOWNSCALE_TAPS_PER_AXIS: usize = 4;

#[derive(Debug, Clone)]
pub struct DecodedIconBuffer {
    pub source_width: u32,
    pub width: u32,
    pub height: u32,
    pub scale: i32,
    pub rgba: Arc<[u8]>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct ShmIconLayout {
    pub dim: u32,
    pub offset: usize,
    pub stride: usize,
    pub format: wl_shm::Format,
}

pub(super) enum CopyIconError {
    Protocol(&'static str),
    BadMap,
}

fn is_supported_icon_format(format: wl_shm::Format) -> bool {
    matches!(
        format,
        wl_shm::Format::Argb8888
            | wl_shm::Format::Xrgb8888
            | wl_shm::Format::Abgr8888
            | wl_shm::Format::Xbgr8888
    )
}

fn validate_shm_dimensions(data: &BufferData) -> Result<u32, &'static str> {
    if !is_supported_icon_format(data.format) {
        return Err("unsupported wl_shm format for toplevel icon");
    }
    if data.width <= 0 || data.height <= 0 {
        return Err("icon wl_buffer dimensions must be positive");
    }
    if data.width != data.height {
        return Err("icon wl_buffer must be square");
    }
    let dim = u32::try_from(data.width).map_err(|_| "icon wl_buffer dimension overflow")?;
    if dim > MAX_TOPLEVEL_ICON_DIMENSION {
        return Err("icon wl_buffer exceeds maximum allowed dimension");
    }
    Ok(dim)
}

fn validate_shm_bounds(
    data: &BufferData,
    dim: u32,
    pool_len: usize,
) -> Result<(usize, usize), &'static str> {
    let dim_usize = usize::try_from(dim).map_err(|_| "icon wl_buffer dimension overflow")?;
    let row_bytes = dim_usize
        .checked_mul(4)
        .ok_or("icon wl_buffer row bytes overflow")?;
    let offset = usize::try_from(data.offset).map_err(|_| "icon wl_buffer offset must be >= 0")?;
    let stride = usize::try_from(data.stride).map_err(|_| "icon wl_buffer stride must be >= 0")?;
    if stride < row_bytes {
        return Err("icon wl_buffer stride is smaller than row width");
    }
    let last_row_offset = (dim_usize - 1)
        .checked_mul(stride)
        .and_then(|v| offset.checked_add(v))
        .ok_or("icon wl_buffer layout overflow")?;
    let required_end = last_row_offset
        .checked_add(row_bytes)
        .ok_or("icon wl_buffer layout overflow")?;
    let max_mapped = isize::MAX as usize;
    if required_end > pool_len || pool_len > max_mapped {
        return Err("icon wl_buffer extends beyond wl_shm_pool size");
    }
    Ok((offset, stride))
}

pub(super) fn validate_shm_icon_layout(
    data: &BufferData,
    pool_len: usize,
) -> Result<ShmIconLayout, &'static str> {
    let dim = validate_shm_dimensions(data)?;
    let (offset, stride) = validate_shm_bounds(data, dim, pool_len)?;
    Ok(ShmIconLayout {
        dim,
        offset,
        stride,
        format: data.format,
    })
}

fn unpremultiply_channel(c: u8, a: u8) -> u8 {
    let numerator = u32::from(c) * 255 + u32::from(a) / 2;
    (numerator / u32::from(a)).min(255) as u8
}

pub(super) fn unpremultiply_rgba(premul: [u8; 4]) -> [u8; 4] {
    let [r, g, b, a] = premul;
    if a == 255 {
        return [r, g, b, 255];
    }
    if a == 0 {
        return [0, 0, 0, 0];
    }
    [
        unpremultiply_channel(r, a),
        unpremultiply_channel(g, a),
        unpremultiply_channel(b, a),
        a,
    ]
}

pub(super) fn decode_pixel_premul_rgba(format: wl_shm::Format, raw: [u8; 4]) -> [u8; 4] {
    let word = u32::from_ne_bytes(raw);
    match format {
        wl_shm::Format::Argb8888 => {
            let a = (word >> 24) as u8;
            if a == 0 {
                return [0, 0, 0, 0];
            }
            [(word >> 16) as u8, (word >> 8) as u8, word as u8, a]
        }
        wl_shm::Format::Xrgb8888 => [(word >> 16) as u8, (word >> 8) as u8, word as u8, 255],
        wl_shm::Format::Abgr8888 => {
            let a = (word >> 24) as u8;
            if a == 0 {
                return [0, 0, 0, 0];
            }
            [word as u8, (word >> 8) as u8, (word >> 16) as u8, a]
        }
        wl_shm::Format::Xbgr8888 => [word as u8, (word >> 8) as u8, (word >> 16) as u8, 255],
        _ => [0, 0, 0, 0],
    }
}

#[expect(
    unsafe_code,
    reason = "Smithay's wl_shm::with_buffer_contents exposes a raw *const u8 into a client MAP_SHARED pool; volatile [u8; 4] loads have alignment 1 and avoid UB from aliasing &[u8] slices or concurrent client writes without F_SEAL_WRITE"
)]
fn read_volatile_pixel(ptr: *const u8, byte_offset: usize) -> [u8; 4] {
    let pixel_ptr = ptr.wrapping_byte_add(byte_offset).cast::<[u8; 4]>();
    // SAFETY: callers validate `ptr` is non-null and `byte_offset + 4 <= pool_len <= isize::MAX`
    // via `validate_shm_icon_layout`. Smithay guarantees `ptr` is mapped and readable for
    // `pool_len` bytes during `with_buffer_contents` and installs a SIGBUS handler covering
    // truncated backing files. `[u8; 4]` has alignment 1 and accepts all bit patterns, so a
    // volatile read never constructs a shared `&[u8]` over mutable client memory.
    unsafe { pixel_ptr.read_volatile() }
}

fn read_shm_verbatim(ptr: *const u8, layout: ShmIconLayout) -> Vec<u8> {
    let dim = layout.dim as usize;
    let mut rgba = vec![0u8; dim * dim * 4];
    for y in 0..dim {
        let row_offset = layout.offset + y * layout.stride;
        let dst_row = &mut rgba[y * dim * 4..(y + 1) * dim * 4];
        for (x, dst_px) in dst_row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let raw = read_volatile_pixel(ptr, row_offset + x * 4);
            let premul = decode_pixel_premul_rgba(layout.format, raw);
            *dst_px = unpremultiply_rgba(premul);
        }
    }
    rgba
}

fn sample_box_pixel(
    ptr: *const u8,
    layout: ShmIconLayout,
    dst_dim: usize,
    dst_xy: (usize, usize),
) -> [u8; 4] {
    let (dx, dy) = dst_xy;
    let src_dim = layout.dim as usize;
    let x0 = (dx * src_dim) / dst_dim;
    let x1 = ((dx + 1) * src_dim) / dst_dim;
    let y0 = (dy * src_dim) / dst_dim;
    let y1 = ((dy + 1) * src_dim) / dst_dim;
    let x_step = (x1 - x0).div_ceil(MAX_DOWNSCALE_TAPS_PER_AXIS).max(1);
    let y_step = (y1 - y0).div_ceil(MAX_DOWNSCALE_TAPS_PER_AXIS).max(1);

    let mut sums = [0u32; 4];
    let mut count = 0u32;
    for sy in (y0..y1).step_by(y_step) {
        let row_offset = layout.offset + sy * layout.stride;
        for sx in (x0..x1).step_by(x_step) {
            let raw = read_volatile_pixel(ptr, row_offset + sx * 4);
            let premul = decode_pixel_premul_rgba(layout.format, raw);
            for (sum, ch) in sums.iter_mut().zip(premul) {
                *sum += u32::from(ch);
            }
            count += 1;
        }
    }
    let half = count / 2;
    let avg = [
        ((sums[0] + half) / count) as u8,
        ((sums[1] + half) / count) as u8,
        ((sums[2] + half) / count) as u8,
        ((sums[3] + half) / count) as u8,
    ];
    unpremultiply_rgba(avg)
}

fn read_shm_downscaled(ptr: *const u8, layout: ShmIconLayout, dst_dim: u32) -> Vec<u8> {
    let dst = dst_dim as usize;
    let mut rgba = vec![0u8; dst * dst * 4];
    for dy in 0..dst {
        let dst_row = &mut rgba[dy * dst * 4..(dy + 1) * dst * 4];
        for (dx, dst_px) in dst_row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *dst_px = sample_box_pixel(ptr, layout, dst, (dx, dy));
        }
    }
    rgba
}

pub(super) fn copy_shm_icon_rgba(
    buffer: &WlBuffer,
    scale: i32,
) -> Result<DecodedIconBuffer, CopyIconError> {
    if !(1..=MAX_ICON_SCALE).contains(&scale) {
        return Err(CopyIconError::Protocol(
            "icon buffer scale must be between 1 and 16",
        ));
    }
    let copied = with_buffer_contents(buffer, |ptr, pool_len, data| {
        if ptr.is_null() {
            return Err(CopyIconError::BadMap);
        }
        let layout = validate_shm_icon_layout(&data, pool_len).map_err(CopyIconError::Protocol)?;
        let stored_dim = layout.dim.min(MAX_STORED_ICON_DIMENSION);
        let rgba = if layout.dim > stored_dim {
            read_shm_downscaled(ptr, layout, stored_dim)
        } else {
            read_shm_verbatim(ptr, layout)
        };
        Ok(DecodedIconBuffer {
            source_width: layout.dim,
            width: stored_dim,
            height: stored_dim,
            scale,
            rgba: Arc::from(rgba),
        })
    });
    match copied {
        Ok(inner) => inner,
        Err(BufferAccessError::NotManaged) => Err(CopyIconError::Protocol(
            "the wl_buffer must be backed by wl_shm",
        )),
        Err(BufferAccessError::BadMap) => Err(CopyIconError::BadMap),
        Err(BufferAccessError::NotReadable | BufferAccessError::NotWritable) => {
            Err(CopyIconError::Protocol("failed to read wl_shm icon buffer"))
        }
    }
}

pub(super) fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(rgba).ok()?;
    }
    Some(out)
}
