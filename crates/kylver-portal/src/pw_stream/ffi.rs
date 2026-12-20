// SPDX-License-Identifier: MIT

//! Access to mapped planes and metadata while a PipeWire buffer is dequeued.
use super::*;

fn valid_array<T>(ptr: *mut T, count: usize) -> bool {
    !ptr.is_null() && count != 0 && ptr.is_aligned()
}

fn fits_meta<T>(ptr: *mut T, size: usize) -> bool {
    !ptr.is_null() && size >= size_of::<T>() && ptr.is_aligned()
}

/// Lifetime-tied RAII wrapper around a dequeued PipeWire `pw_buffer`.
///
/// Borrows `&'a Stream` exclusively for the duration between `pw_stream_dequeue_buffer`
/// and `pw_stream_queue_buffer`, guaranteeing the buffer is returned to PipeWire on [`Self::queue`]
/// or [`Drop`] without exposing raw pointers or unbounded lifetimes to callers.
pub(super) struct DequeuedBuffer<'a> {
    stream: &'a Stream,
    raw: NonNull<pw_sys::pw_buffer>,
}

impl<'a> DequeuedBuffer<'a> {
    /// Dequeues the next available PipeWire buffer from `stream`.
    pub(super) fn dequeue(stream: &'a Stream) -> Option<Self> {
        #[expect(
            unsafe_code,
            reason = "pipewire 0.8 requires dequeue_raw_buffer to access spa_buffer metadata and mapped plane pointers"
        )]
        // SAFETY: `stream` is a live PipeWire stream accessed exclusively on the
        // `pw-screencast` main-loop thread; `dequeue_raw_buffer` returns either NULL or a
        // valid `pw_buffer` owned by `stream` until queued back.
        let raw = unsafe { stream.dequeue_raw_buffer() };
        NonNull::new(raw).map(|raw| Self { stream, raw })
    }

    /// Copies packed frame bytes into PipeWire's mapped primary plane (`spa_data[0].data`)
    /// without modifying `spa_data[0].fd` or `spa_data[0].type_`, and updates `spa_chunk`.
    pub(super) fn populate_primary_plane_from_bytes(&mut self, bytes: &[u8], stride: i32) -> bool {
        let Some(spa_buf) = self.spa_buffer() else {
            return false;
        };
        // SAFETY: `spa_buf` belongs exclusively to `self` while this buffer is dequeued.
        let Some(datas) = ({
            #[expect(
                unsafe_code,
                reason = "borrowing PipeWire spa_data slice scoped strictly to &mut self"
            )]
            // SAFETY: `spa_buf` is valid, aligned, and uniquely owned by `self` until `Drop`.
            unsafe {
                spa_buffer_datas_mut(spa_buf)
            }
        }) else {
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
        let Some(chunk) = ({
            #[expect(
                unsafe_code,
                reason = "borrowing PipeWire spa_chunk scoped strictly to &mut self"
            )]
            // SAFETY: `plane.chunk` is owned by `self`'s dequeued `pw_buffer` and checked for
            // non-null and alignment inside `spa_data_chunk_mut`.
            unsafe {
                spa_data_chunk_mut(plane.chunk)
            }
        }) else {
            return false;
        };

        #[expect(
            unsafe_code,
            reason = "copying frame bytes into PipeWire-mapped spa_data.data buffer"
        )]
        // SAFETY: `plane.data` is non-null and PipeWire guarantees at least `maxsize >= bytes.len()`
        // writable bytes that do not overlap `bytes`.
        unsafe {
            copy_to_mem_ptr(plane.data, maxsize, bytes);
        }

        chunk.offset = 0;
        chunk.size = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        chunk.stride = stride;
        chunk.flags = 0;
        true
    }

    /// Marks the primary plane's `spa_chunk` as empty and corrupted (`SPA_CHUNK_FLAG_CORRUPTED`)
    /// when frame population fails so consumers discard the recycled buffer cleanly.
    pub(super) fn mark_primary_plane_corrupted(&mut self) {
        let Some(spa_buf) = self.spa_buffer() else {
            return;
        };
        let Some(datas) = ({
            #[expect(
                unsafe_code,
                reason = "borrowing PipeWire spa_data slice to flag corrupted chunk"
            )]
            // SAFETY: `spa_buf` is valid, aligned, and uniquely owned by `self` until `Drop`.
            unsafe {
                spa_buffer_datas_mut(spa_buf)
            }
        }) else {
            return;
        };
        if let Some(plane) = datas.first_mut()
            && let Some(chunk) = ({
                #[expect(
                    unsafe_code,
                    reason = "borrowing PipeWire spa_chunk to set SPA_CHUNK_FLAG_CORRUPTED"
                )]
                // SAFETY: `plane.chunk` is owned by `self`'s dequeued `pw_buffer`.
                unsafe {
                    spa_data_chunk_mut(plane.chunk)
                }
            })
        {
            chunk.offset = 0;
            chunk.size = 0;
            chunk.stride = 0;
            chunk.flags = spa_sys::SPA_CHUNK_FLAG_CORRUPTED as i32;
        }
    }

    fn metas(&mut self) -> Option<&[spa_sys::spa_meta]> {
        let spa_buf = self.spa_buffer()?;
        #[expect(
            unsafe_code,
            reason = "borrowing PipeWire metadata only while the buffer is dequeued"
        )]
        // SAFETY: self exclusively owns the aligned buffer until Drop and bounds the slice lifetime.
        unsafe {
            spa_buffer_metas(spa_buf)
        }
    }

    /// Populates `SPA_META_Header`, `SPA_META_VideoDamage`, and `SPA_META_Cursor` entries on
    /// the dequeued buffer (explicitly invalidating stale `SPA_META_Cursor` metadata with
    /// `id = 0` when `cursor` is `None`).
    pub(super) fn write_metas(&mut self, frame: &PwVideoFrame, seq: u64, damage: &[DamageRect]) {
        let Some(metas) = self.metas() else {
            return;
        };
        for meta in metas {
            match meta.type_ {
                spa_sys::SPA_META_Header => {
                    let header = spa_sys::spa_meta_header {
                        flags: 0,
                        offset: 0,
                        pts: frame.pts_ns,
                        dts_offset: 0,
                        seq,
                    };
                    #[expect(
                        unsafe_code,
                        reason = "writing SPA_META_Header into PipeWire-owned metadata memory"
                    )]
                    // SAFETY: `meta.data` and `meta.size` come from `self`'s dequeued `spa_buffer`
                    // and `write_meta_header` verifies non-null, alignment, and size.
                    unsafe {
                        write_meta_header(meta.data, meta.size as usize, header);
                    }
                }
                spa_sys::SPA_META_VideoDamage => {
                    #[expect(
                        unsafe_code,
                        reason = "writing SPA_META_VideoDamage regions into PipeWire-owned metadata memory"
                    )]
                    // SAFETY: `meta.data` and `meta.size` come from `self`'s dequeued `spa_buffer`
                    // and `write_meta_damage_regions` verifies non-null, alignment, and capacity.
                    unsafe {
                        write_meta_damage_regions(meta.data, meta.size as usize, damage);
                    }
                }
                spa_sys::SPA_META_Cursor => {
                    if let Some(cursor_state) = frame.cursor.as_ref() {
                        #[expect(
                            unsafe_code,
                            reason = "writing SPA_META_Cursor into PipeWire-owned metadata memory"
                        )]
                        // SAFETY: `meta.data` and `meta.size` come from `self`'s dequeued
                        // `spa_buffer` and `write_meta_cursor` validates alignment and bounds.
                        unsafe {
                            write_meta_cursor(meta.data, meta.size as usize, cursor_state);
                        }
                    } else {
                        #[expect(
                            unsafe_code,
                            reason = "invalidating stale SPA_META_Cursor entry on recycled buffer"
                        )]
                        // SAFETY: `meta.data` and `meta.size` come from `self`'s dequeued
                        // `spa_buffer` and `write_meta_cursor_invalid` checks alignment and size.
                        unsafe {
                            write_meta_cursor_invalid(meta.data, meta.size as usize);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Returns this buffer to its owning PipeWire stream.
    pub(super) fn queue(self) {
        drop(self);
    }

    fn spa_buffer(&self) -> Option<NonNull<spa_sys::spa_buffer>> {
        if !self.raw.as_ptr().is_aligned() {
            return None;
        }
        #[expect(
            unsafe_code,
            reason = "reading pw_buffer.buffer pointer from a live dequeued PipeWire buffer"
        )]
        // SAFETY: `self.raw` is a non-null, aligned `pw_buffer` uniquely owned by `self`
        // until `Drop` calls `queue_raw_buffer`.
        let spa_ptr = unsafe { self.raw.as_ref() }.buffer;
        NonNull::new(spa_ptr).filter(|ptr| ptr.as_ptr().is_aligned())
    }
}

impl Drop for DequeuedBuffer<'_> {
    fn drop(&mut self) {
        #[expect(
            unsafe_code,
            reason = "returning a dequeued pw_buffer to its owning PipeWire stream on queue/drop"
        )]
        // SAFETY: `self.raw` was obtained from `dequeue_raw_buffer` on `self.stream` on the
        // `pw-screencast` main-loop thread and is queued back exactly once here.
        unsafe {
            self.stream.queue_raw_buffer(self.raw.as_ptr());
        }
    }
}

/// Returns `true` when `stream` is currently driving the PipeWire graph (`PW_STREAM_FLAG_DRIVER`).
pub(super) fn stream_is_driving(stream: &Stream) -> bool {
    #[expect(
        unsafe_code,
        reason = "pipewire 0.9 gates Stream::is_driving behind feature v0_3_34; calling pw_stream_is_driving directly"
    )]
    // SAFETY: `stream.as_raw_ptr()` is a live `pw_stream` accessed on the `pw-screencast`
    // main-loop thread.
    unsafe {
        pw_sys::pw_stream_is_driving(stream.as_raw_ptr())
    }
}

/// Triggers a PipeWire graph processing cycle on a driving output stream after queueing a frame.
pub(super) fn stream_trigger_process(stream: &Stream) {
    #[expect(
        unsafe_code,
        reason = "pipewire 0.9 gates Stream::trigger_process behind feature v0_3_34; calling pw_stream_trigger_process directly"
    )]
    // SAFETY: `stream.as_raw_ptr()` is a live `pw_stream` accessed on the `pw-screencast`
    // main-loop thread.
    let res = unsafe { pw_sys::pw_stream_trigger_process(stream.as_raw_ptr()) };
    if res < 0 {
        debug!(
            errno = -res,
            "pw_stream_trigger_process returned negative status"
        );
    }
}

/// Borrows `spa_buffer.datas` as a mutable slice tied to the lifetime of the caller's borrow.
///
/// # Safety
/// `spa_buf` must point to a valid, aligned `spa_buffer` uniquely owned by the current thread
/// for the entire duration of lifetime `'a`, and `datas` must point to `n_datas` valid
/// contiguous `spa_data` entries.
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
    // SAFETY: Caller guarantees `datas_ptr` points to `n_datas` contiguous, aligned, uniquely
    // owned `spa_data` entries valid for `'a`.
    let slice = unsafe { std::slice::from_raw_parts_mut(datas_ptr, n_datas) };
    Some(slice)
}

/// Borrows `spa_buffer.metas` as a shared slice tied to the lifetime of the caller's borrow.
///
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
    // SAFETY: Caller guarantees `metas_ptr` points to `n_metas` contiguous, aligned `spa_meta`
    // descriptors valid for `'a`.
    let slice = unsafe { std::slice::from_raw_parts(metas_ptr, n_metas) };
    Some(slice)
}

/// Borrows a `spa_chunk` pointer mutably after verifying non-null and alignment.
///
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
    // SAFETY: `chunk_ptr` was checked non-null and aligned, and caller guarantees exclusive
    // ownership for `'a`.
    unsafe { chunk_ptr.as_mut() }
}

/// Copies `src` (clamped to `maxsize`) into a writable non-overlapping destination pointer.
///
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
    // SAFETY: Caller guarantees `dst` is valid for `maxsize >= len` writable bytes
    // non-overlapping with `src`.
    unsafe {
        ptr::copy_nonoverlapping(src.as_ptr(), dst.cast::<u8>(), len);
    }
}

/// Writes `header` into a PipeWire `SPA_META_Header` slot.
///
/// # Safety
/// If `meta_data` is non-null, it must point to at least `meta_size` writable bytes uniquely
/// owned by the current thread for the duration of this call.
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
    // SAFETY: `dst` is non-null, aligned for `spa_meta_header`, and caller guarantees at least
    // `meta_size >= size_of::<spa_meta_header>()` writable bytes.
    unsafe {
        ptr::write(dst, header);
    }
    true
}

/// Writes a single `spa_meta_region` at `base.add(index)`.
///
/// # Safety
/// `base` must be non-null, aligned for `spa_meta_region`, and valid for writes at offset
/// `index`.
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

/// Writes up to [`MAX_DAMAGE_RECTS`] clamped damage regions (plus a terminating `0×0` sentinel
/// when capacity permits) into a `SPA_META_VideoDamage` metadata slot.
///
/// # Safety
/// If `meta_data` is non-null, it must point to at least `meta_size` writable bytes uniquely
/// owned by the current thread for the duration of this call.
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
        // SAFETY: `idx < count <= capacity`, `base` is non-null/aligned, and `meta_size` covers
        // `capacity` entries.
        unsafe {
            write_single_region(base, idx, region);
        }
    }

    // Write an empty terminating sentinel region when slots remain, matching PipeWire's
    // `spa_meta_region_is_valid` convention.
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
        // SAFETY: `count < capacity`, `base` is non-null/aligned, and `meta_size` covers
        // `capacity` entries.
        unsafe {
            write_single_region(base, count, sentinel);
        }
    }

    count
}

/// Writes an invalid (`id = 0`) `SPA_META_Cursor` header to clear stale cursor metadata on a
/// recycled PipeWire buffer when no cursor update is attached.
///
/// # Safety
/// If `meta_data` is non-null, it must point to at least `meta_size` writable bytes uniquely
/// owned by the current thread for the duration of this call.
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

/// Writes `SPA_META_Cursor` (position, hotspot, and optional embedded `spa_meta_bitmap` +
/// sprite pixels) into a PipeWire metadata slot with strict checked geometry validation.
///
/// # Safety
/// If `meta_data` is non-null, it must point to at least `meta_size` writable bytes uniquely
/// owned by the current thread for the duration of this call.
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
        // SAFETY: cursor_bitmap checked header capacity and the const assertions guarantee alignment.
        unsafe {
            write_bitmap_struct_at(base_u8, cursor_hdr_size, meta_bitmap);
        }
        if let Some(pixels) = pixels {
            // SAFETY: cursor_bitmap checked the full byte range; pixels are separate capture storage.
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
        // Non-zero valid SPA video format with 0x0 size signals an intentionally hidden
        // cursor while keeping `spa_meta_bitmap_is_valid` true for OBS/WebRTC consumers.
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

/// Writes `val` to `dst`.
///
/// # Safety
/// `dst` must be non-null, aligned for `spa_meta_cursor`, and valid for writes.
#[expect(
    unsafe_code,
    reason = "writing SPA_META_Cursor header into validated metadata buffer"
)]
unsafe fn write_cursor_struct(dst: *mut spa_sys::spa_meta_cursor, val: spa_sys::spa_meta_cursor) {
    // SAFETY: Caller verified `dst` is non-null, aligned for `spa_meta_cursor`, and in-bounds.
    unsafe {
        ptr::write(dst, val);
    }
}

/// Writes `val` at `base.add(byte_offset)`.
///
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

    // SAFETY: `bitmap_ptr` is non-null, in-bounds, and verified aligned for `spa_meta_bitmap`.
    unsafe {
        ptr::write(bitmap_ptr, val);
    }
}

/// Copies `pixels` at `base.add(byte_offset)`.
///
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
