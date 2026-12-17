// SPDX-License-Identifier: MIT

//! Wayland surface buffer extraction, `wl_shm` bounds validation, and Smithay format/transform mapping.

use kylver_core::Rect;
use kylver_gpu::{OutputTransform, ShmPixelFormat};
use smithay::{
    backend::renderer::utils::{
        Buffer as RendererBuffer, CommitCounter, RendererSurfaceState, with_renderer_surface_state,
    },
    reexports::wayland_server::protocol::{wl_buffer::WlBuffer, wl_shm, wl_surface::WlSurface},
    utils::Transform,
    wayland::{
        compositor::{BufferAssignment, SurfaceAttributes, with_states},
        shm::{BufferData, with_buffer_contents},
    },
};

pub(super) struct ExtractedSurfaceBuffer {
    pub(super) wl_buffer: WlBuffer,
    pub(super) held_buffer: Option<RendererBuffer>,
    pub(super) surface_size: (i32, i32),
    pub(super) src_uv: Rect,
    pub(super) commit: Option<CommitCounter>,
    pub(super) buffer_transform: OutputTransform,
    pub(super) is_opaque: bool,
}

pub(super) enum SurfaceBufferExtract {
    Renderer(ExtractedSurfaceBuffer),
    FallbackNew(ExtractedSurfaceBuffer),
    FallbackRemoved,
    FallbackUnchanged,
    None,
}

fn extract_from_renderer_state(rs: &RendererSurfaceState) -> Option<ExtractedSurfaceBuffer> {
    let buffer = rs.buffer()?.clone();
    let wl_buffer: WlBuffer = (*buffer).clone();
    let buf_logical = rs.buffer_size()?;
    let view = rs.view();
    let dst = view.map(|v| v.dst).unwrap_or(buf_logical);
    let valid_buf = buf_logical.w > 0 && buf_logical.h > 0;
    let src_uv = match (view, valid_buf) {
        (Some(v), true) => {
            let bw = f64::from(buf_logical.w);
            let bh = f64::from(buf_logical.h);
            Rect::new(
                (v.src.loc.x / bw).clamp(0.0, 1.0) as f32,
                (v.src.loc.y / bh).clamp(0.0, 1.0) as f32,
                (v.src.size.w / bw).clamp(0.0, 1.0) as f32,
                (v.src.size.h / bh).clamp(0.0, 1.0) as f32,
            )
        }
        _ => Rect::new(0.0, 0.0, 1.0, 1.0),
    };

    let commit = rs.current_commit();
    let is_opaque = rs.opaque_regions().is_some_and(|regions| {
        regions
            .iter()
            .any(|r| r.loc.x <= 0 && r.loc.y <= 0 && r.size.w >= dst.w && r.size.h >= dst.h)
    });

    Some(ExtractedSurfaceBuffer {
        wl_buffer,
        held_buffer: Some(buffer),
        surface_size: (dst.w.max(1), dst.h.max(1)),
        src_uv,
        commit: Some(commit),
        buffer_transform: map_smithay_transform(rs.buffer_transform()),
        is_opaque,
    })
}

fn extract_from_fallback_attributes(surface: &WlSurface) -> SurfaceBufferExtract {
    with_states(surface, |states| {
        let mut guard = states.cached_state.get::<SurfaceAttributes>();
        let attrs = guard.current();
        match attrs.buffer.take() {
            Some(BufferAssignment::NewBuffer(wl_buffer)) => {
                let Some(dims) = smithay::backend::renderer::buffer_dimensions(&wl_buffer) else {
                    wl_buffer.release();
                    return SurfaceBufferExtract::None;
                };
                let scale = attrs.buffer_scale.max(1);
                let logical_w = (dims.w / scale).max(1);
                let logical_h = (dims.h / scale).max(1);
                SurfaceBufferExtract::FallbackNew(ExtractedSurfaceBuffer {
                    wl_buffer,
                    held_buffer: None,
                    surface_size: (logical_w, logical_h),
                    src_uv: Rect::new(0.0, 0.0, 1.0, 1.0),
                    commit: None,
                    buffer_transform: map_smithay_transform(attrs.buffer_transform.into()),
                    is_opaque: false,
                })
            }
            Some(BufferAssignment::Removed) => SurfaceBufferExtract::FallbackRemoved,
            None => SurfaceBufferExtract::FallbackUnchanged,
        }
    })
}

pub(super) fn extract_surface_buffer_state(surface: &WlSurface) -> SurfaceBufferExtract {
    if let Some(maybe_buf) =
        with_renderer_surface_state(surface, |rs| extract_from_renderer_state(rs))
    {
        return match maybe_buf {
            Some(buf) => SurfaceBufferExtract::Renderer(buf),
            None => SurfaceBufferExtract::None,
        };
    }

    // Fallback when `track_renderer_buffers == false` (e.g., headless unit tests): take newly
    // attached buffers out of `SurfaceAttributes` so copied SHM/single-pixel buffers are released
    // cleanly without fabricating a fake `CommitCounter`.
    extract_from_fallback_attributes(surface)
}

pub(super) const fn map_smithay_transform(transform: Transform) -> OutputTransform {
    match transform {
        Transform::Normal => OutputTransform::Normal,
        Transform::_90 => OutputTransform::Rotate90,
        Transform::_180 => OutputTransform::Rotate180,
        Transform::_270 => OutputTransform::Rotate270,
        Transform::Flipped => OutputTransform::Flipped,
        Transform::Flipped90 => OutputTransform::Flipped90,
        Transform::Flipped180 => OutputTransform::Flipped180,
        Transform::Flipped270 => OutputTransform::Flipped270,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ValidatedShmCopy {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) stride: u32,
    pub(super) offset: usize,
    pub(super) byte_len: usize,
    pub(super) format: ShmPixelFormat,
}

pub(super) fn validate_shm_copy_params(
    data: BufferData,
    pool_len: usize,
) -> Result<ValidatedShmCopy, String> {
    let format = map_wl_shm_format(data.format)
        .ok_or_else(|| format!("unsupported wl_shm format {:?}", data.format))?;
    let width = u32::try_from(data.width).map_err(|_| "negative wl_shm width".to_owned())?;
    let height = u32::try_from(data.height).map_err(|_| "negative wl_shm height".to_owned())?;
    let stride = u32::try_from(data.stride).map_err(|_| "negative wl_shm stride".to_owned())?;
    let offset = usize::try_from(data.offset).map_err(|_| "negative wl_shm offset".to_owned())?;
    if width == 0 || height == 0 {
        return Err("empty wl_shm buffer dimensions".to_owned());
    }
    let row_bytes = width
        .checked_mul(4)
        .ok_or_else(|| "wl_shm row byte overflow".to_owned())?;
    if stride < row_bytes {
        return Err("wl_shm stride smaller than row bytes".to_owned());
    }
    let byte_len = (stride as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| "wl_shm buffer byte length overflow".to_owned())?;
    let end = offset
        .checked_add(byte_len)
        .ok_or_else(|| "wl_shm pool end overflow".to_owned())?;
    if end > pool_len {
        return Err("wl_shm buffer exceeds shm pool bounds".to_owned());
    }
    if isize::try_from(end).is_err() {
        return Err("wl_shm buffer span exceeds isize::MAX".to_owned());
    }
    Ok(ValidatedShmCopy {
        width,
        height,
        stride,
        offset,
        byte_len,
        format,
    })
}

/// Borrows a validated client `wl_shm` pixel slice directly from Smithay's SIGBUS-guarded
/// `with_buffer_contents` mapping without allocating or copying into an intermediate `Vec<u8>`.
#[expect(
    unsafe_code,
    reason = "Smithay 0.7's wl_shm::with_buffer_contents exposes a raw *const u8 into the SIGBUS-guarded shm pool mapping; constructing a tightly scoped &[u8] inside the closure enables zero-copy wgpu::Queue::write_texture uploads"
)]
pub(super) fn with_wl_shm_buffer_bytes<T, F>(buffer: &WlBuffer, f: F) -> Result<T, String>
where
    F: FnOnce(ValidatedShmCopy, &[u8]) -> T,
{
    with_buffer_contents(buffer, |ptr, pool_len, data| {
        let validated = validate_shm_copy_params(data, pool_len)?;
        if ptr.is_null() {
            return Err("null wl_shm pool mapping pointer".to_owned());
        }
        let src_ptr = ptr.wrapping_add(validated.offset);
        if src_ptr.is_null() {
            return Err("null wl_shm buffer slice pointer".to_owned());
        }
        // SAFETY:
        // - `ptr` is non-null and backed by Smithay's `RwLock<MemMap>` read guard + thread-local
        //   SIGBUS handler for the entire duration of this closure.
        // - `validate_shm_copy_params` verified `validated.offset + validated.byte_len <= pool_len`
        //   and `<= isize::MAX`, with `validated.byte_len >= 4`, so `src_ptr` is non-null,
        //   trivially aligned for `u8` (align = 1), and valid for reads of `validated.byte_len`
        //   initialized bytes within a single mapped object.
        // - Per the Wayland `wl_shm` protocol, the client must not mutate this committed buffer
        //   until the compositor sends `wl_buffer.release` (which happens strictly after this
        //   closure returns).
        // - The slice lifetime is strictly confined to `f` inside this closure and never escapes.
        let pixels = unsafe { std::slice::from_raw_parts(src_ptr, validated.byte_len) };
        Ok(f(validated, pixels))
    })
    .map_err(|err| format!("wl_shm read error: {err:?}"))?
}

pub(super) const fn map_wl_shm_format(format: wl_shm::Format) -> Option<ShmPixelFormat> {
    match format {
        wl_shm::Format::Argb8888 => Some(ShmPixelFormat::Argb8888),
        wl_shm::Format::Xrgb8888 => Some(ShmPixelFormat::Xrgb8888),
        wl_shm::Format::Abgr8888 => Some(ShmPixelFormat::Abgr8888),
        wl_shm::Format::Xbgr8888 => Some(ShmPixelFormat::Xbgr8888),
        _ => None,
    }
}
