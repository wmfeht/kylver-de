// SPDX-License-Identifier: MIT

use std::{
    ffi::{CStr, c_char},
    os::fd::AsRawFd,
};

use super::{slots::SlotBacking, *};

#[expect(
    dead_code,
    reason = "PipeWire 1.2+ ABI constant reserved for explicit SPA_DATA_SyncObj attachment"
)]
pub(crate) const SPA_DATA_SYNCOBJ: u32 = 5;
pub(crate) const SPA_META_SYNC_TIMELINE: u32 = 9;
#[expect(
    dead_code,
    reason = "PipeWire 1.2+ ABI constant reserved for explicit SPA_PARAM_BUFFERS_metaType negotiation"
)]
pub(crate) const SPA_PARAM_BUFFERS_META_TYPE: u32 = 7;
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "PipeWire 1.2+ ABI flag pinned by unit tests and used once syncobj timelines are attached"
    )
)]
pub(crate) const SPA_META_SYNC_TIMELINE_UNSCHEDULED_RELEASE: u32 = 1 << 0;
pub(crate) const SPA_VIDEO_TRANSFER_SMPTE2084: u32 = 14;
pub(crate) const SPA_VIDEO_COLOR_PRIMARIES_BT2020: u32 = 7;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SpaMetaSyncTimeline {
    pub(crate) flags: u32,
    pub(crate) padding: u32,
    pub(crate) acquire_point: u64,
    pub(crate) release_point: u64,
}

const _: () = {
    assert!(size_of::<SpaMetaSyncTimeline>() == 24);
};

#[expect(
    unsafe_code,
    reason = "declaring libpipewire's pw_get_library_version C symbol for runtime PipeWire 1.2+ feature gating"
)]
unsafe extern "C" {
    fn pw_get_library_version() -> *const c_char;
}

#[must_use]
pub fn parse_pipewire_version(version: &str) -> Option<(u32, u32, u32)> {
    let mut parts = version.trim().split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let micro_raw = parts.next()?;
    let micro_digits: String = micro_raw.chars().take_while(char::is_ascii_digit).collect();
    if micro_digits.is_empty() {
        return None;
    }
    let micro = micro_digits.parse::<u32>().ok()?;
    Some((major, minor, micro))
}

#[must_use]
pub fn pipewire_library_version() -> Option<(u32, u32, u32)> {
    #[expect(
        unsafe_code,
        reason = "calling pw_get_library_version to read libpipewire's static version string"
    )]
    // SAFETY: `pw_get_library_version` returns a pointer to a static NUL-terminated string.
    let ptr = unsafe { pw_get_library_version() };
    if ptr.is_null() {
        return None;
    }
    #[expect(
        unsafe_code,
        reason = "converting static C string returned by pw_get_library_version"
    )]
    // SAFETY: `ptr` is non-null and points to libpipewire's static NUL-terminated version string.
    let version = unsafe { CStr::from_ptr(ptr) }.to_str().ok()?;
    parse_pipewire_version(version)
}

#[must_use]
pub fn pipewire_supports_sync_timeline() -> bool {
    pipewire_library_version().is_some_and(|v| v >= (1, 2, 0))
}

fn valid_array<T>(ptr: *mut T, count: usize) -> bool {
    !ptr.is_null() && count != 0 && ptr.is_aligned()
}

fn fits_meta<T>(ptr: *mut T, size: usize) -> bool {
    !ptr.is_null() && size >= size_of::<T>() && ptr.is_aligned()
}

pub(super) fn stream_dequeue_raw_buffer(stream: &Stream) -> Option<NonNull<pw_sys::pw_buffer>> {
    #[expect(
        unsafe_code,
        reason = "dequeue_raw_buffer is required to manage explicit ALLOC_BUFFERS slots without RAII auto-queue"
    )]
    // SAFETY: `stream` is live and accessed strictly on the `pw-screencast` main-loop thread
    // with no RefCell borrow held.
    let raw = unsafe { stream.dequeue_raw_buffer() };
    NonNull::new(raw)
}

pub(super) fn stream_queue_raw_buffer(stream: &Stream, raw: NonNull<pw_sys::pw_buffer>) {
    #[expect(
        unsafe_code,
        reason = "returning an explicitly tracked pw_buffer to PipeWire after populating or invalidating chunks"
    )]
    // SAFETY: `raw` came from `stream_dequeue_raw_buffer` on `stream` and is queued once here.
    unsafe {
        stream.queue_raw_buffer(raw.as_ptr());
    }
}

pub(super) fn stream_is_driving(stream: &Stream) -> bool {
    #[expect(
        unsafe_code,
        reason = "pipewire 0.9 gates Stream::is_driving behind feature v0_3_34; calling pw_stream_is_driving directly"
    )]
    // SAFETY: `stream.as_raw_ptr()` is a live `pw_stream` accessed on the `pw-screencast` thread.
    unsafe {
        pw_sys::pw_stream_is_driving(stream.as_raw_ptr())
    }
}

pub(super) fn stream_trigger_process(stream: &Stream) {
    #[expect(
        unsafe_code,
        reason = "pipewire 0.9 gates Stream::trigger_process behind feature v0_3_34; calling pw_stream_trigger_process directly"
    )]
    // SAFETY: `stream.as_raw_ptr()` is a live `pw_stream` accessed on the `pw-screencast` thread.
    let res = unsafe { pw_sys::pw_stream_trigger_process(stream.as_raw_ptr()) };
    if res < 0 {
        debug!(
            errno = -res,
            "pw_stream_trigger_process returned negative status"
        );
    }
}

fn spa_buffer_from_pw(raw: NonNull<pw_sys::pw_buffer>) -> Option<NonNull<spa_sys::spa_buffer>> {
    if !raw.as_ptr().is_aligned() {
        return None;
    }
    #[expect(
        unsafe_code,
        reason = "reading pw_buffer.buffer pointer inside PipeWire buffer callback or queue path"
    )]
    // SAFETY: `raw` is a live, aligned `pw_buffer` owned by the current PipeWire callback/thread.
    let spa_ptr = unsafe { raw.as_ref() }.buffer;
    NonNull::new(spa_ptr).filter(|ptr| ptr.as_ptr().is_aligned())
}

pub(super) fn populate_slot_data(
    raw: NonNull<pw_sys::pw_buffer>,
    backing: &SlotBacking,
) -> (bool, bool) {
    let Some(spa_buf) = spa_buffer_from_pw(raw) else {
        return (false, false);
    };
    let has_cursor_meta = buffer_has_meta(spa_buf, spa_sys::SPA_META_Cursor);
    let Some(datas) = borrow_planes_mut(spa_buf) else {
        return (false, has_cursor_meta);
    };
    let ok = match backing {
        SlotBacking::Dmabuf(alloc) => populate_dmabuf_planes(datas, alloc),
        SlotBacking::MemFd {
            file,
            stride,
            byte_size,
            ..
        } => populate_memfd_planes(datas, file.as_raw_fd(), *stride, *byte_size),
    };
    if !ok {
        invalidate_planes_slice(datas);
    }
    (ok, has_cursor_meta)
}

fn populate_dmabuf_planes(
    datas: &mut [spa_sys::spa_data],
    alloc: &crate::dmabuf_pool::AllocatedDmabuf,
) -> bool {
    let planes = &alloc.descriptor.planes;
    if planes.is_empty() || datas.len() < planes.len() {
        return false;
    }
    for (idx, plane) in planes.iter().enumerate() {
        let size = alloc.plane_sizes.get(idx).copied().unwrap_or(0);
        let data = &mut datas[idx];
        data.type_ = DataType::DmaBuf.as_raw();
        data.flags = spa_sys::SPA_DATA_FLAG_READABLE;
        data.fd = i64::from(plane.fd.as_raw_fd());
        data.mapoffset = 0;
        data.maxsize = size.saturating_add(plane.offset);
        data.data = ptr::null_mut();
        reset_chunk(
            data.chunk,
            plane.offset,
            0,
            i32::try_from(plane.stride).unwrap_or(i32::MAX),
            spa_sys::SPA_CHUNK_FLAG_EMPTY as i32,
        );
    }
    invalidate_planes_slice(&mut datas[planes.len()..]);
    true
}

fn populate_memfd_planes(
    datas: &mut [spa_sys::spa_data],
    raw_fd: i32,
    stride: u32,
    byte_size: usize,
) -> bool {
    let Some(primary) = datas.first_mut() else {
        return false;
    };
    primary.type_ = DataType::MemFd.as_raw();
    primary.flags = spa_sys::SPA_DATA_FLAG_READABLE
        | spa_sys::SPA_DATA_FLAG_WRITABLE
        | spa_sys::SPA_DATA_FLAG_MAPPABLE;
    primary.fd = i64::from(raw_fd);
    primary.mapoffset = 0;
    primary.maxsize = u32::try_from(byte_size).unwrap_or(u32::MAX);
    primary.data = ptr::null_mut();
    reset_chunk(
        primary.chunk,
        0,
        0,
        i32::try_from(stride).unwrap_or(i32::MAX),
        spa_sys::SPA_CHUNK_FLAG_EMPTY as i32,
    );
    invalidate_planes_slice(&mut datas[1..]);
    true
}

pub(super) fn invalidate_slot_data(raw: NonNull<pw_sys::pw_buffer>) {
    let Some(spa_buf) = spa_buffer_from_pw(raw) else {
        return;
    };
    if let Some(datas) = borrow_planes_mut(spa_buf) {
        invalidate_planes_slice(datas);
    }
}

fn invalidate_planes_slice(datas: &mut [spa_sys::spa_data]) {
    for data in datas {
        data.type_ = DataType::Invalid.as_raw();
        data.flags = 0;
        data.fd = -1;
        data.mapoffset = 0;
        data.maxsize = 0;
        data.data = ptr::null_mut();
        reset_chunk(data.chunk, 0, 0, 0, spa_sys::SPA_CHUNK_FLAG_EMPTY as i32);
    }
}

pub(super) fn mark_all_planes_empty(raw: NonNull<pw_sys::pw_buffer>) {
    let Some(spa_buf) = spa_buffer_from_pw(raw) else {
        return;
    };
    if let Some(datas) = borrow_planes_mut(spa_buf) {
        for data in datas {
            reset_chunk(data.chunk, 0, 0, 0, spa_sys::SPA_CHUNK_FLAG_EMPTY as i32);
        }
    }
}

pub(super) fn mark_all_planes_populated(raw: NonNull<pw_sys::pw_buffer>, backing: &SlotBacking) {
    let Some(spa_buf) = spa_buffer_from_pw(raw) else {
        return;
    };
    let Some(datas) = borrow_planes_mut(spa_buf) else {
        return;
    };
    match backing {
        SlotBacking::Dmabuf(alloc) => {
            for (idx, plane) in alloc.descriptor.planes.iter().enumerate() {
                if let Some(data) = datas.get_mut(idx) {
                    let available = data.maxsize.saturating_sub(plane.offset);
                    let size = alloc
                        .plane_sizes
                        .get(idx)
                        .copied()
                        .unwrap_or(available)
                        .min(available);
                    reset_chunk(
                        data.chunk,
                        plane.offset,
                        size,
                        i32::try_from(plane.stride).unwrap_or(i32::MAX),
                        0,
                    );
                }
            }
        }
        SlotBacking::MemFd {
            stride, byte_size, ..
        } => {
            if let Some(data) = datas.first_mut() {
                let size = u32::try_from(*byte_size)
                    .unwrap_or(u32::MAX)
                    .min(data.maxsize);
                reset_chunk(
                    data.chunk,
                    0,
                    size,
                    i32::try_from(*stride).unwrap_or(i32::MAX),
                    0,
                );
            }
        }
    }
}

pub(super) fn populate_legacy_mem_plane(
    raw: NonNull<pw_sys::pw_buffer>,
    bytes: &[u8],
    stride: i32,
) -> bool {
    let Some(spa_buf) = spa_buffer_from_pw(raw) else {
        return false;
    };
    let Some(datas) = borrow_planes_mut(spa_buf) else {
        return false;
    };
    let Some(plane) = datas.first_mut() else {
        return false;
    };
    if plane.data.is_null() {
        return false;
    }
    let maxsize = plane.maxsize as usize;
    if bytes.len() > maxsize {
        return false;
    }
    #[expect(
        unsafe_code,
        reason = "copying frame bytes into legacy PipeWire-mapped spa_data.data buffer"
    )]
    // SAFETY: `plane.data` is non-null with `maxsize >= bytes.len()` writable non-overlapping bytes.
    unsafe {
        copy_to_mem_ptr(plane.data, maxsize, bytes);
    }
    reset_chunk(
        plane.chunk,
        0,
        u32::try_from(bytes.len()).unwrap_or(u32::MAX),
        stride,
        0,
    );
    true
}

pub(super) fn mark_primary_plane_corrupted(raw: NonNull<pw_sys::pw_buffer>) {
    let Some(spa_buf) = spa_buffer_from_pw(raw) else {
        return;
    };
    if let Some(datas) = borrow_planes_mut(spa_buf)
        && let Some(plane) = datas.first_mut()
    {
        reset_chunk(
            plane.chunk,
            0,
            0,
            0,
            spa_sys::SPA_CHUNK_FLAG_CORRUPTED as i32,
        );
    }
}

pub(super) fn write_buffer_metas(
    raw: NonNull<pw_sys::pw_buffer>,
    pts_ns: i64,
    seq: u64,
    damage: &[DamageRect],
    cursor: Option<&CursorState>,
) {
    let Some(spa_buf) = spa_buffer_from_pw(raw) else {
        return;
    };
    let Some(metas) = borrow_metas(spa_buf) else {
        return;
    };
    for meta in metas {
        write_single_meta(meta, pts_ns, seq, damage, cursor);
    }
}

pub(super) fn buffer_has_cursor_meta(raw: NonNull<pw_sys::pw_buffer>) -> bool {
    spa_buffer_from_pw(raw).is_some_and(|buf| buffer_has_meta(buf, spa_sys::SPA_META_Cursor))
}

fn buffer_has_meta(spa_buf: NonNull<spa_sys::spa_buffer>, meta_type: u32) -> bool {
    borrow_metas(spa_buf).is_some_and(|metas| metas.iter().any(|m| m.type_ == meta_type))
}

fn borrow_planes_mut<'a>(
    spa_buf: NonNull<spa_sys::spa_buffer>,
) -> Option<&'a mut [spa_sys::spa_data]> {
    #[expect(
        unsafe_code,
        reason = "borrowing PipeWire spa_data slice scoped to the current callback/queue operation"
    )]
    // SAFETY: `spa_buf` is valid, aligned, and uniquely owned for this call.
    unsafe {
        spa_buffer_datas_mut(spa_buf)
    }
}

fn borrow_metas<'a>(spa_buf: NonNull<spa_sys::spa_buffer>) -> Option<&'a [spa_sys::spa_meta]> {
    #[expect(
        unsafe_code,
        reason = "borrowing PipeWire spa_meta slice scoped to the current callback/queue operation"
    )]
    // SAFETY: `spa_buf` is valid, aligned, and owned by the current callback/queue operation.
    unsafe {
        spa_buffer_metas(spa_buf)
    }
}

fn reset_chunk(
    chunk_ptr: *mut spa_sys::spa_chunk,
    offset: u32,
    size: u32,
    stride: i32,
    flags: i32,
) {
    #[expect(
        unsafe_code,
        reason = "mutating PipeWire spa_chunk fields on a buffer owned by this thread"
    )]
    // SAFETY: `chunk_ptr` is validated non-null and aligned inside `spa_data_chunk_mut`.
    let Some(chunk) = (unsafe { spa_data_chunk_mut(chunk_ptr) }) else {
        return;
    };
    chunk.offset = offset;
    chunk.size = size;
    chunk.stride = stride;
    chunk.flags = flags;
}

fn write_single_meta(
    meta: &spa_sys::spa_meta,
    pts_ns: i64,
    seq: u64,
    damage: &[DamageRect],
    cursor: Option<&CursorState>,
) {
    match meta.type_ {
        spa_sys::SPA_META_Header => {
            let header = spa_sys::spa_meta_header {
                flags: 0,
                offset: 0,
                pts: pts_ns,
                dts_offset: 0,
                seq,
            };
            #[expect(
                unsafe_code,
                reason = "writing SPA_META_Header into PipeWire-owned metadata memory"
            )]
            // SAFETY: `meta.data`/`meta.size` belong to the owned `spa_buffer` and are bounds-checked.
            unsafe {
                write_meta_header(meta.data, meta.size as usize, header);
            }
        }
        spa_sys::SPA_META_VideoDamage => {
            #[expect(
                unsafe_code,
                reason = "writing SPA_META_VideoDamage regions into PipeWire-owned metadata memory"
            )]
            // SAFETY: `meta.data`/`meta.size` belong to the owned `spa_buffer` and are bounds-checked.
            unsafe {
                write_meta_damage_regions(meta.data, meta.size as usize, damage);
            }
        }
        spa_sys::SPA_META_Cursor => {
            if let Some(cursor_state) = cursor {
                #[expect(
                    unsafe_code,
                    reason = "writing SPA_META_Cursor into PipeWire-owned metadata memory"
                )]
                // SAFETY: `meta.data`/`meta.size` belong to the owned `spa_buffer` and are bounds-checked.
                unsafe {
                    write_meta_cursor(meta.data, meta.size as usize, cursor_state);
                }
            } else {
                #[expect(
                    unsafe_code,
                    reason = "invalidating stale SPA_META_Cursor entry on recycled buffer"
                )]
                // SAFETY: `meta.data`/`meta.size` belong to the owned `spa_buffer` and are bounds-checked.
                unsafe {
                    write_meta_cursor_invalid(meta.data, meta.size as usize);
                }
            }
        }
        _ => {}
    }
}

/// # Safety
/// `spa_buf` must point to a valid, aligned `spa_buffer` uniquely owned by the current thread
/// for `'a`, and `datas` must point to `n_datas` valid contiguous `spa_data` entries.
#[expect(
    unsafe_code,
    reason = "borrowing PipeWire-allocated spa_buffer.datas array behind raw pointer"
)]
unsafe fn spa_buffer_datas_mut<'a>(
    spa_buf: NonNull<spa_sys::spa_buffer>,
) -> Option<&'a mut [spa_sys::spa_data]> {
    // SAFETY: Caller guarantees `spa_buf` is valid, aligned, and exclusively owned for `'a`.
    let buf_ref = unsafe { spa_buf.as_ref() };
    let (datas_ptr, n_datas) = (buf_ref.datas, buf_ref.n_datas as usize);
    if !valid_array(datas_ptr, n_datas) {
        return None;
    }
    // SAFETY: Caller guarantees `datas_ptr` points to `n_datas` contiguous aligned `spa_data`.
    Some(unsafe { std::slice::from_raw_parts_mut(datas_ptr, n_datas) })
}

/// # Safety
/// `spa_buf` must point to a valid, aligned `spa_buffer` owned by the current thread for `'a`,
/// and `metas` must point to `n_metas` valid contiguous `spa_meta` entries.
#[expect(
    unsafe_code,
    reason = "borrowing PipeWire-allocated spa_buffer.metas array behind raw pointer"
)]
unsafe fn spa_buffer_metas<'a>(
    spa_buf: NonNull<spa_sys::spa_buffer>,
) -> Option<&'a [spa_sys::spa_meta]> {
    // SAFETY: Caller guarantees `spa_buf` is valid and aligned for `'a`.
    let buf_ref = unsafe { spa_buf.as_ref() };
    let (metas_ptr, n_metas) = (buf_ref.metas, buf_ref.n_metas as usize);
    if !valid_array(metas_ptr, n_metas) {
        return None;
    }
    // SAFETY: Caller guarantees `metas_ptr` points to `n_metas` contiguous aligned `spa_meta`.
    Some(unsafe { std::slice::from_raw_parts(metas_ptr, n_metas) })
}

/// # Safety
/// If non-null, `chunk_ptr` must point to a valid, uniquely owned `spa_chunk` for `'a`.
#[expect(
    unsafe_code,
    reason = "obtaining mutable reference to PipeWire spa_chunk metadata"
)]
unsafe fn spa_data_chunk_mut<'a>(
    chunk_ptr: *mut spa_sys::spa_chunk,
) -> Option<&'a mut spa_sys::spa_chunk> {
    if chunk_ptr.is_null() || !chunk_ptr.is_aligned() {
        return None;
    }
    // SAFETY: `chunk_ptr` is non-null, aligned, and uniquely owned for `'a`.
    unsafe { chunk_ptr.as_mut() }
}

/// # Safety
/// If `dst` is non-null and `src` is non-empty, `dst` must point to at least `maxsize`
/// writable bytes that do not overlap `src`.
#[expect(
    unsafe_code,
    reason = "copying frame pixels into a PipeWire-mapped buffer plane"
)]
unsafe fn copy_to_mem_ptr(dst: *mut c_void, maxsize: usize, src: &[u8]) {
    let len = src.len().min(maxsize);
    if dst.is_null() || len == 0 {
        return;
    }
    // SAFETY: Caller guarantees `dst` is valid for `maxsize >= len` non-overlapping bytes.
    unsafe {
        ptr::copy_nonoverlapping(src.as_ptr(), dst.cast::<u8>(), len);
    }
}

/// # Safety
/// If `meta_data` is non-null, it must point to at least `meta_size` writable bytes uniquely
/// owned by the current thread for this call.
#[expect(
    unsafe_code,
    reason = "writing SPA_META_Header struct into PipeWire-allocated metadata slot"
)]
pub(super) unsafe fn write_meta_header(
    meta_data: *mut c_void,
    meta_size: usize,
    header: spa_sys::spa_meta_header,
) -> bool {
    let dst = meta_data.cast::<spa_sys::spa_meta_header>();
    if !fits_meta(dst, meta_size) {
        return false;
    }
    // SAFETY: `dst` is non-null, aligned, and fits `spa_meta_header`.
    unsafe {
        ptr::write(dst, header);
    }
    true
}

/// # Safety
/// If `meta_data` is non-null, it must point to at least `meta_size` writable bytes uniquely
/// owned by the current thread for this call.
#[expect(
    unsafe_code,
    reason = "writing SPA_META_SyncTimeline struct into PipeWire-allocated metadata slot"
)]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "writer is pinned by ABI unit tests and used once syncobj timelines are attached"
    )
)]
pub(super) unsafe fn write_meta_sync_timeline(
    meta_data: *mut c_void,
    meta_size: usize,
    timeline: SpaMetaSyncTimeline,
) -> bool {
    let dst = meta_data.cast::<SpaMetaSyncTimeline>();
    if !fits_meta(dst, meta_size) {
        return false;
    }
    // SAFETY: `dst` is non-null, aligned, and fits `SpaMetaSyncTimeline`.
    unsafe {
        ptr::write(dst, timeline);
    }
    true
}

/// # Safety
/// `base` must be non-null, aligned for `spa_meta_region`, and valid for writes at `index`.
#[expect(
    unsafe_code,
    reason = "writing SPA_META_VideoDamage entry into bounds-checked metadata array"
)]
unsafe fn write_single_region(
    base: *mut spa_sys::spa_meta_region,
    index: usize,
    region: spa_sys::spa_meta_region,
) {
    // SAFETY: Caller verified `index < capacity` within the allocated `spa_meta_region` array.
    let slot_ptr = unsafe { base.add(index) };
    // SAFETY: `slot_ptr` is in-bounds, non-null, and properly aligned for `spa_meta_region`.
    unsafe {
        ptr::write(slot_ptr, region);
    }
}

/// # Safety
/// If `meta_data` is non-null, it must point to at least `meta_size` writable bytes uniquely
/// owned by the current thread for this call.
#[expect(
    unsafe_code,
    reason = "populating SPA_META_VideoDamage regions in PipeWire-allocated metadata slot"
)]
pub(super) unsafe fn write_meta_damage_regions(
    meta_data: *mut c_void,
    meta_size: usize,
    clamped_rects: &[DamageRect],
) -> usize {
    let entry_size = size_of::<spa_sys::spa_meta_region>();
    let base = meta_data.cast::<spa_sys::spa_meta_region>();
    if entry_size == 0 || !fits_meta(base, meta_size) {
        return 0;
    }
    let capacity = (meta_size / entry_size).min(MAX_DAMAGE_RECTS);
    let count = clamped_rects.len().min(capacity);

    for (idx, rect) in clamped_rects.iter().take(count).enumerate() {
        let region = spa_sys::spa_meta_region {
            region: spa_sys::spa_region {
                position: spa_sys::spa_point {
                    x: rect.x,
                    y: rect.y,
                },
                size: spa_sys::spa_rectangle {
                    width: u32::try_from(rect.width).unwrap_or(0),
                    height: u32::try_from(rect.height).unwrap_or(0),
                },
            },
        };
        // SAFETY: `idx < count <= capacity`, `base` is non-null/aligned, and `meta_size` fits.
        unsafe {
            write_single_region(base, idx, region);
        }
    }

    if count < capacity {
        let sentinel = spa_sys::spa_meta_region {
            region: spa_sys::spa_region {
                position: spa_sys::spa_point { x: 0, y: 0 },
                size: spa_sys::spa_rectangle {
                    width: 0,
                    height: 0,
                },
            },
        };
        // SAFETY: `count < capacity`, `base` is non-null/aligned, and `meta_size` fits.
        unsafe {
            write_single_region(base, count, sentinel);
        }
    }

    count
}

/// # Safety
/// If `meta_data` is non-null, it must point to at least `meta_size` writable bytes uniquely
/// owned by the current thread for this call.
#[expect(
    unsafe_code,
    reason = "writing id = 0 SPA_META_Cursor invalidation header"
)]
pub(super) unsafe fn write_meta_cursor_invalid(meta_data: *mut c_void, meta_size: usize) -> bool {
    let dst = meta_data.cast::<spa_sys::spa_meta_cursor>();
    if !fits_meta(dst, meta_size) {
        return false;
    }
    let invalid = spa_sys::spa_meta_cursor {
        id: 0,
        flags: 0,
        position: spa_sys::spa_point { x: 0, y: 0 },
        hotspot: spa_sys::spa_point { x: 0, y: 0 },
        bitmap_offset: 0,
    };
    // SAFETY: `dst` is non-null, aligned for `spa_meta_cursor`, and `meta_size` fits it.
    unsafe {
        write_cursor_struct(dst, invalid);
    }
    true
}

/// # Safety
/// If `meta_data` is non-null, it must point to at least `meta_size` writable bytes uniquely
/// owned by the current thread for this call.
#[expect(
    unsafe_code,
    reason = "writing SPA_META_Cursor header, embedded bitmap, and sprite pixels"
)]
pub(super) unsafe fn write_meta_cursor(
    meta_data: *mut c_void,
    meta_size: usize,
    cursor: &CursorState,
) -> bool {
    const {
        assert!(
            size_of::<spa_sys::spa_meta_cursor>()
                .is_multiple_of(align_of::<spa_sys::spa_meta_bitmap>())
        );
        assert!(align_of::<spa_sys::spa_meta_cursor>() >= align_of::<spa_sys::spa_meta_bitmap>());
    }

    let cursor_hdr_size = size_of::<spa_sys::spa_meta_cursor>();
    let bitmap_hdr_size = size_of::<spa_sys::spa_meta_bitmap>();
    let cursor_ptr = meta_data.cast::<spa_sys::spa_meta_cursor>();
    if !fits_meta(cursor_ptr, meta_size) {
        return false;
    }

    let base_u8 = meta_data.cast::<u8>();
    let cursor_id = u32::try_from(cursor.generation.max(1)).unwrap_or(1);

    let bitmap = cursor_bitmap(cursor, meta_size);
    let bitmap_offset = if bitmap.is_some() {
        u32::try_from(cursor_hdr_size).unwrap_or(0)
    } else {
        0
    };

    let meta_cursor = spa_sys::spa_meta_cursor {
        id: cursor_id,
        flags: 0,
        position: spa_sys::spa_point {
            x: cursor.x,
            y: cursor.y,
        },
        hotspot: spa_sys::spa_point {
            x: cursor.hotspot_x,
            y: cursor.hotspot_y,
        },
        bitmap_offset,
    };
    // SAFETY: `cursor_ptr` is non-null, aligned, and `meta_size >= cursor_hdr_size`.
    unsafe {
        write_cursor_struct(cursor_ptr, meta_cursor);
    }

    if let Some((meta_bitmap, pixels)) = bitmap {
        // SAFETY: `cursor_bitmap` checked header capacity and const assertions guarantee alignment.
        unsafe {
            write_bitmap_struct_at(base_u8, cursor_hdr_size, meta_bitmap);
        }
        if let Some(pixels) = pixels {
            // SAFETY: `cursor_bitmap` checked the full byte range; pixels are separate storage.
            unsafe {
                copy_bitmap_pixels_at(base_u8, cursor_hdr_size + bitmap_hdr_size, pixels);
            }
        }
    }
    true
}

fn cursor_bitmap(
    cursor: &CursorState,
    meta_size: usize,
) -> Option<(spa_sys::spa_meta_bitmap, Option<&[u8]>)> {
    let cursor_hdr_size = size_of::<spa_sys::spa_meta_cursor>();
    let bitmap_hdr_size = size_of::<spa_sys::spa_meta_bitmap>();
    if !cursor.visible {
        if cursor_hdr_size.checked_add(bitmap_hdr_size)? > meta_size {
            return None;
        }
        let empty_bitmap = spa_sys::spa_meta_bitmap {
            format: cursor.bitmap_format.to_spa_video_format().as_raw(),
            size: spa_sys::spa_rectangle {
                width: 0,
                height: 0,
            },
            stride: 0,
            offset: 0,
        };
        return Some((empty_bitmap, None));
    }
    let pixels = cursor_pixels(cursor)?;
    let total_needed = cursor_hdr_size
        .checked_add(bitmap_hdr_size)?
        .checked_add(pixels.len())?;
    if total_needed > meta_size {
        return None;
    }
    let meta_bitmap = spa_sys::spa_meta_bitmap {
        format: cursor.bitmap_format.to_spa_video_format().as_raw(),
        size: spa_sys::spa_rectangle {
            width: cursor.bitmap_width,
            height: cursor.bitmap_height,
        },
        stride: i32::try_from(cursor.bitmap_stride).unwrap_or(0),
        offset: u32::try_from(bitmap_hdr_size).unwrap_or(0),
    };
    Some((meta_bitmap, Some(pixels)))
}

fn cursor_pixels(cursor: &CursorState) -> Option<&[u8]> {
    let bytes = cursor.bitmap_bytes.as_deref()?;
    if cursor.bitmap_width == 0 || cursor.bitmap_height == 0 {
        return None;
    }
    let min_stride = cursor.bitmap_width.checked_mul(4)?;
    if cursor.bitmap_stride < min_stride || i32::try_from(cursor.bitmap_stride).is_err() {
        return None;
    }
    let stride_usize = usize::try_from(cursor.bitmap_stride).ok()?;
    let height_usize = usize::try_from(cursor.bitmap_height).ok()?;
    let required_bytes = stride_usize.checked_mul(height_usize)?;
    if required_bytes == 0 || required_bytes > bytes.len() {
        return None;
    }
    Some(&bytes[..required_bytes])
}

/// # Safety
/// `dst` must be non-null, aligned for `spa_meta_cursor`, and valid for writes.
#[expect(
    unsafe_code,
    reason = "writing SPA_META_Cursor header into validated metadata buffer"
)]
unsafe fn write_cursor_struct(dst: *mut spa_sys::spa_meta_cursor, val: spa_sys::spa_meta_cursor) {
    // SAFETY: Caller verified `dst` is non-null, aligned, and in-bounds.
    unsafe {
        ptr::write(dst, val);
    }
}

/// # Safety
/// `base.add(byte_offset)` must be in-bounds of the caller's writable metadata allocation and
/// aligned for `spa_meta_bitmap`.
#[expect(
    unsafe_code,
    reason = "writing embedded spa_meta_bitmap into SPA_META_Cursor payload"
)]
unsafe fn write_bitmap_struct_at(base: *mut u8, byte_offset: usize, val: spa_sys::spa_meta_bitmap) {
    // SAFETY: Caller verified `byte_offset + size_of::<spa_meta_bitmap>() <= meta_size`.
    let bitmap_ptr = unsafe { base.add(byte_offset) }.cast::<spa_sys::spa_meta_bitmap>();
    if !bitmap_ptr.is_aligned() {
        return;
    }
    // SAFETY: `bitmap_ptr` is non-null, in-bounds, and aligned for `spa_meta_bitmap`.
    unsafe {
        ptr::write(bitmap_ptr, val);
    }
}

/// # Safety
/// `base.add(byte_offset)` must point to at least `pixels.len()` writable bytes non-overlapping
/// with `pixels`.
#[expect(
    unsafe_code,
    reason = "copying cursor sprite pixels into SPA_META_Cursor payload"
)]
unsafe fn copy_bitmap_pixels_at(base: *mut u8, byte_offset: usize, pixels: &[u8]) {
    // SAFETY: Caller verified `byte_offset + pixels.len() <= meta_size`.
    let dst = unsafe { base.add(byte_offset) };
    // SAFETY: `dst` points to `pixels.len()` writable in-bounds bytes non-overlapping with `pixels`.
    unsafe {
        ptr::copy_nonoverlapping(pixels.as_ptr(), dst, pixels.len());
    }
}
