// SPDX-License-Identifier: MIT

use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::PathBuf;
use std::ptr::NonNull;

use kylver_protocol::recorder::{Hdr10Metadata, RecordingRingFormat};

#[derive(Clone, Debug)]
pub struct EncoderOpenConfig {
    pub output_path: String,
    pub encoder_name: String,
    pub render_node_path: Option<String>,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub is_hdr10: bool,
    pub has_audio: bool,
    pub input_format: RecordingRingFormat,
    pub hdr_metadata: Option<Hdr10Metadata>,
}

#[derive(Clone, Copy, Debug)]
pub struct MemPlane<'a> {
    pub data: &'a [u8],
    pub stride: u32,
    pub offset: u32,
}

#[derive(Clone, Debug)]
pub struct DmaBufFrame {
    pub fds: [RawFd; 4],
    pub offsets: [u32; 4],
    pub strides: [u32; 4],
    pub num_planes: u32,
    pub drm_fourcc: u32,
    pub modifier: u64,
    pub total_size: u64,
}

pub trait RecorderEncoderBackend: Send {
    fn encoder_name(&self) -> &str;
    fn push_mem_frame(&mut self, planes: &[MemPlane<'_>], pts_us: i64) -> Result<(), String>;
    fn push_dmabuf_frame(&mut self, frame: &DmaBufFrame, pts_us: i64) -> Result<(), String>;
    fn push_audio_f32le(
        &mut self,
        samples: &[f32],
        num_frames: u32,
        pts_us: i64,
        drift_compensation_samples: i32,
    ) -> Result<(), String>;
    fn flush_heartbeat(&mut self, pts_us: i64) -> Result<(), String>;
    fn finish(&mut self, final_pts_us: i64) -> Result<(), String>;
}

pub struct MemMap {
    ptr: NonNull<u8>,
    len: usize,
}

#[expect(
    unsafe_code,
    reason = "mmap/munmap boundary quarantined in libav module for MemFd recording ring slots"
)]
impl MemMap {
    pub fn map_readonly(fd: RawFd, len: usize) -> Result<Self, String> {
        if len == 0 {
            return Err("cannot mmap zero-length memfd slot".to_owned());
        }
        // SAFETY: fd is a valid open descriptor owned by the caller's File for the mapping lifetime,
        // len is non-zero, and the mapping is read-only.
        let addr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if addr == libc::MAP_FAILED {
            return Err(format!(
                "mmap(fd={fd}, len={len}) failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let ptr = NonNull::new(addr.cast::<u8>())
            .ok_or_else(|| "mmap returned null pointer".to_owned())?;
        Ok(Self { ptr, len })
    }

    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: self.ptr points to a valid read-only mapping of self.len bytes until Drop calls munmap.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

#[expect(
    unsafe_code,
    reason = "munmap releases mapping created by MemMap::map_readonly"
)]
impl Drop for MemMap {
    fn drop(&mut self) {
        // SAFETY: self.ptr and self.len came from a successful libc::mmap call and are unmapped once.
        let _ = unsafe { libc::munmap(self.ptr.as_ptr().cast(), self.len) };
    }
}

const DMA_BUF_SYNC_READ: u64 = 1;
const DMA_BUF_SYNC_START: u64 = 0;
const DMA_BUF_SYNC_END: u64 = 1 << 2;
const DMA_BUF_BASE: u64 = b'b' as u64;
const DMA_BUF_IOCTL_SYNC: libc::c_ulong =
    ((1_u64 << 30) | (8_u64 << 16) | (DMA_BUF_BASE << 8)) as libc::c_ulong;

#[repr(C)]
struct DmaBufSync {
    flags: u64,
}

#[expect(
    unsafe_code,
    reason = "DMA_BUF_IOCTL_SYNC ioctl quarantined in libav module"
)]
pub fn dmabuf_sync_read(fd: RawFd, start: bool) {
    let flag = DMA_BUF_SYNC_READ
        | if start {
            DMA_BUF_SYNC_START
        } else {
            DMA_BUF_SYNC_END
        };
    let sync = DmaBufSync { flags: flag };
    // SAFETY: fd is an open descriptor and sync points to a valid initialized DmaBufSync struct.
    // On plain memfds the kernel returns ENOTTY/EINVAL which is intentionally ignored.
    let _ = unsafe { libc::ioctl(fd, DMA_BUF_IOCTL_SYNC, &sync) };
}

#[expect(
    unsafe_code,
    reason = "setpriority call quarantined in libav module to lower recorder worker priority gently"
)]
pub fn lower_process_nice(target_nice: i32) {
    let clamped = target_nice.clamp(0, 19);
    // SAFETY: getpriority/setpriority with PRIO_PROCESS and who=0 only inspects/lowers the current process.
    let current = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
    if current < clamped {
        // SAFETY: PRIO_PROCESS with who=0 applies the clamped non-negative nice level to this process.
        let _ = unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, clamped) };
    }
}

#[expect(
    unsafe_code,
    reason = "Adopting an inherited CLI --ipc-fd after validating it via fcntl(F_GETFD)"
)]
pub fn adopt_inherited_fd(raw_fd: RawFd) -> Result<OwnedFd, String> {
    if raw_fd < 0 {
        return Err(format!("invalid inherited fd {raw_fd}"));
    }
    // SAFETY: F_GETFD probes whether raw_fd refers to an open descriptor without mutating it.
    let flags = unsafe { libc::fcntl(raw_fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(format!(
            "inherited fd {raw_fd} is not open: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: F_GETFD succeeded and CLI contract transfers exclusive ownership of raw_fd to this process.
    Ok(unsafe { OwnedFd::from_raw_fd(raw_fd) })
}

#[must_use]
pub const fn libav_available() -> bool {
    cfg!(has_libav)
}

#[must_use]
pub fn vulkan_video_compiled_in() -> bool {
    #[cfg(has_libav)]
    {
        ffi::vulkan_video_compiled_in()
    }
    #[cfg(not(has_libav))]
    {
        false
    }
}

#[must_use]
pub fn probe_encoder(encoder_name: &str, render_node_path: Option<&str>) -> bool {
    #[cfg(has_libav)]
    {
        ffi::probe_encoder(encoder_name, render_node_path)
    }
    #[cfg(not(has_libav))]
    {
        let _ = render_node_path;
        matches!(encoder_name, "libx264" | "libx265")
    }
}

pub fn open_encoder(
    cfg: &EncoderOpenConfig,
    force_mock: bool,
) -> Result<Box<dyn RecorderEncoderBackend>, String> {
    if force_mock {
        return Ok(Box::new(MockEncoder::open(cfg)?));
    }
    #[cfg(has_libav)]
    {
        Ok(Box::new(ffi::LibavEncoder::open(cfg)?))
    }
    #[cfg(not(has_libav))]
    {
        Ok(Box::new(MockEncoder::open(cfg)?))
    }
}

#[derive(Debug)]
pub struct MockEncoder {
    encoder_name: String,
    output_path: PathBuf,
    video_frames: u64,
    audio_chunks: u64,
    heartbeats: u64,
    last_pts_us: i64,
}

impl MockEncoder {
    pub fn open(cfg: &EncoderOpenConfig) -> Result<Self, String> {
        if cfg.width < 2 || cfg.height < 2 {
            return Err("video dimensions must be >= 2x2".to_owned());
        }
        Ok(Self {
            encoder_name: format!("mock:{}", cfg.encoder_name),
            output_path: PathBuf::from(&cfg.output_path),
            video_frames: 0,
            audio_chunks: 0,
            heartbeats: 0,
            last_pts_us: 0,
        })
    }
}

impl RecorderEncoderBackend for MockEncoder {
    fn encoder_name(&self) -> &str {
        &self.encoder_name
    }

    fn push_mem_frame(&mut self, planes: &[MemPlane<'_>], pts_us: i64) -> Result<(), String> {
        if planes.is_empty() {
            return Err("mock encoder received empty plane list".to_owned());
        }
        self.video_frames += 1;
        self.last_pts_us = pts_us;
        Ok(())
    }

    fn push_dmabuf_frame(&mut self, frame: &DmaBufFrame, pts_us: i64) -> Result<(), String> {
        if frame.num_planes == 0 {
            return Err("mock encoder received empty DMA-BUF frame".to_owned());
        }
        self.video_frames += 1;
        self.last_pts_us = pts_us;
        Ok(())
    }

    fn push_audio_f32le(
        &mut self,
        _samples: &[f32],
        num_frames: u32,
        _pts_us: i64,
        _drift_compensation_samples: i32,
    ) -> Result<(), String> {
        if num_frames > 0 {
            self.audio_chunks += 1;
        }
        Ok(())
    }

    fn flush_heartbeat(&mut self, pts_us: i64) -> Result<(), String> {
        if self.video_frames > 0 {
            self.heartbeats += 1;
            self.last_pts_us = pts_us;
        }
        Ok(())
    }

    fn finish(&mut self, final_pts_us: i64) -> Result<(), String> {
        self.last_pts_us = self.last_pts_us.max(final_pts_us);
        let mut file: File = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&self.output_path)
            .map_err(|err| format!("mock encoder failed to open output: {err}"))?;
        writeln!(
            file,
            "kylver-recorder-mock encoder={} frames={} audio_chunks={} heartbeats={} last_pts_us={}",
            self.encoder_name, self.video_frames, self.audio_chunks, self.heartbeats, self.last_pts_us
        )
        .map_err(|err| format!("mock encoder write failed: {err}"))
    }
}

pub fn file_fd(file: &File) -> RawFd {
    file.as_raw_fd()
}

#[cfg(has_libav)]
mod ffi {
    use super::{CString, DmaBufFrame, EncoderOpenConfig, MemPlane, RecorderEncoderBackend};
    use kylver_protocol::recorder::RecordingRingFormat;
    use std::ffi::{CStr, c_char};
    use std::ptr::NonNull;

    const ERR_CAP: usize = 512;

    enum KylverRecCtx {}

    #[repr(C)]
    struct KylverRecHdrMetadata {
        display_peak_nits: f32,
        display_min_nits: f32,
        max_fall_nits: f32,
        primaries: [[f32; 2]; 3],
        white_point: [f32; 2],
    }

    #[repr(C)]
    struct KylverRecOpenConfig {
        output_path: *const c_char,
        encoder_name: *const c_char,
        render_node_path: *const c_char,
        width: u32,
        height: u32,
        fps: u32,
        is_hdr10: i32,
        has_audio: i32,
        input_format: i32,
        has_hdr_metadata: i32,
        hdr_metadata: KylverRecHdrMetadata,
    }

    #[repr(C)]
    struct KylverRecPlane {
        data: *const u8,
        stride: u32,
        offset: u32,
        size: u32,
    }

    #[repr(C)]
    struct KylverRecDmaBufFrame {
        fds: [i32; 4],
        offsets: [u32; 4],
        strides: [u32; 4],
        num_planes: u32,
        drm_fourcc: u32,
        modifier: u64,
        total_size: u64,
        pts_us: i64,
    }

    #[expect(unsafe_code, reason = "C ABI declarations for libav_shim.c")]
    unsafe extern "C" {
        fn kylver_rec_probe_encoder(
            encoder_name: *const c_char,
            render_node_path: *const c_char,
        ) -> i32;
        fn kylver_rec_vulkan_video_compiled_in() -> i32;
        fn kylver_rec_open(
            cfg: *const KylverRecOpenConfig,
            err_buf: *mut c_char,
            err_cap: u32,
        ) -> *mut KylverRecCtx;
        fn kylver_rec_push_mem_frame(
            ctx: *mut KylverRecCtx,
            planes: *const KylverRecPlane,
            num_planes: u32,
            pts_us: i64,
            err_buf: *mut c_char,
            err_cap: u32,
        ) -> i32;
        fn kylver_rec_push_dmabuf_frame(
            ctx: *mut KylverRecCtx,
            frame: *const KylverRecDmaBufFrame,
            err_buf: *mut c_char,
            err_cap: u32,
        ) -> i32;
        fn kylver_rec_push_audio_f32le(
            ctx: *mut KylverRecCtx,
            samples: *const f32,
            num_frames: u32,
            pts_us: i64,
            drift_compensation_samples: i32,
            err_buf: *mut c_char,
            err_cap: u32,
        ) -> i32;
        fn kylver_rec_flush_heartbeat(
            ctx: *mut KylverRecCtx,
            pts_us: i64,
            err_buf: *mut c_char,
            err_cap: u32,
        ) -> i32;
        fn kylver_rec_finish(
            ctx: *mut KylverRecCtx,
            final_pts_us: i64,
            err_buf: *mut c_char,
            err_cap: u32,
        ) -> i32;
        fn kylver_rec_close(ctx: *mut KylverRecCtx);
    }

    fn format_code(fmt: RecordingRingFormat) -> i32 {
        match fmt {
            RecordingRingFormat::Nv12 => 1,
            RecordingRingFormat::P010 => 2,
            RecordingRingFormat::Xrgb8888 => 3,
            RecordingRingFormat::Xbgr2101010 => 4,
            RecordingRingFormat::MemFdAbgr8888 | RecordingRingFormat::Auto => 5,
            RecordingRingFormat::MemFdXbgr2101010 => 6,
        }
    }

    fn err_from_buf(buf: &[u8; ERR_CAP], fallback: &str) -> String {
        CStr::from_bytes_until_nul(buf)
            .ok()
            .and_then(|s| s.to_str().ok())
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback)
            .to_owned()
    }

    #[expect(unsafe_code, reason = "Call libav_shim version helper")]
    pub(super) fn vulkan_video_compiled_in() -> bool {
        // SAFETY: Pure constant query returning 0 or 1 with no side effects.
        unsafe { kylver_rec_vulkan_video_compiled_in() != 0 }
    }

    #[expect(
        unsafe_code,
        reason = "Probe encoder availability through libav_shim.c"
    )]
    pub(super) fn probe_encoder(encoder_name: &str, render_node_path: Option<&str>) -> bool {
        let Ok(c_name) = CString::new(encoder_name) else {
            return false;
        };
        let c_node = render_node_path.and_then(|p| CString::new(p).ok());
        let node_ptr = c_node.as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
        // SAFETY: c_name is valid NUL-terminated UTF-8 and node_ptr is either null or valid NUL-terminated UTF-8.
        unsafe { kylver_rec_probe_encoder(c_name.as_ptr(), node_ptr) != 0 }
    }

    pub struct LibavEncoder {
        ctx: NonNull<KylverRecCtx>,
        encoder_name: String,
    }

    // SAFETY: KylverRecCtx is exclusively owned behind &mut self and holds no thread-local FFmpeg state.
    #[expect(unsafe_code, reason = "Exclusive ownership of opaque FFmpeg context")]
    unsafe impl Send for LibavEncoder {}

    impl LibavEncoder {
        #[expect(
            unsafe_code,
            reason = "Open FFmpeg muxer/encoder context via libav_shim.c"
        )]
        pub(super) fn open(cfg: &EncoderOpenConfig) -> Result<Self, String> {
            let c_out = CString::new(cfg.output_path.as_str())
                .map_err(|_| "output path contains interior NUL byte".to_owned())?;
            let c_enc = CString::new(cfg.encoder_name.as_str())
                .map_err(|_| "encoder name contains interior NUL byte".to_owned())?;
            let c_node = match &cfg.render_node_path {
                Some(path) => Some(
                    CString::new(path.as_str())
                        .map_err(|_| "render node path contains interior NUL byte".to_owned())?,
                ),
                None => None,
            };
            let hdr = cfg.hdr_metadata.unwrap_or_default();
            let raw_cfg = KylverRecOpenConfig {
                output_path: c_out.as_ptr(),
                encoder_name: c_enc.as_ptr(),
                render_node_path: c_node.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
                width: cfg.width,
                height: cfg.height,
                fps: cfg.fps,
                is_hdr10: i32::from(cfg.is_hdr10),
                has_audio: i32::from(cfg.has_audio),
                input_format: format_code(cfg.input_format),
                has_hdr_metadata: i32::from(cfg.hdr_metadata.is_some()),
                hdr_metadata: KylverRecHdrMetadata {
                    display_peak_nits: hdr.display_peak_nits,
                    display_min_nits: hdr.display_min_nits,
                    max_fall_nits: hdr.max_fall_nits,
                    primaries: hdr.primaries,
                    white_point: hdr.white_point,
                },
            };
            let mut err_buf = [0u8; ERR_CAP];
            // SAFETY: raw_cfg contains valid NUL-terminated pointers outliving this call,
            // and err_buf holds ERR_CAP writable bytes.
            let ptr =
                unsafe { kylver_rec_open(&raw_cfg, err_buf.as_mut_ptr().cast(), ERR_CAP as u32) };
            let ctx = NonNull::new(ptr)
                .ok_or_else(|| err_from_buf(&err_buf, "kylver_rec_open failed"))?;
            Ok(Self {
                ctx,
                encoder_name: cfg.encoder_name.clone(),
            })
        }
    }

    impl RecorderEncoderBackend for LibavEncoder {
        fn encoder_name(&self) -> &str {
            &self.encoder_name
        }

        #[expect(
            unsafe_code,
            reason = "Submit linear memory frame planes to libav_shim.c"
        )]
        fn push_mem_frame(&mut self, planes: &[MemPlane<'_>], pts_us: i64) -> Result<(), String> {
            let ffi_planes: Vec<KylverRecPlane> = planes
                .iter()
                .map(|p| KylverRecPlane {
                    data: p.data.as_ptr(),
                    stride: p.stride,
                    offset: p.offset,
                    size: u32::try_from(p.data.len()).unwrap_or(u32::MAX),
                })
                .collect();
            let mut err_buf = [0u8; ERR_CAP];
            let num_planes = u32::try_from(ffi_planes.len()).unwrap_or(0);
            // SAFETY: self.ctx is valid, ffi_planes borrows live slices for the duration of the call,
            // and err_buf holds ERR_CAP writable bytes.
            let ret = unsafe {
                kylver_rec_push_mem_frame(
                    self.ctx.as_ptr(),
                    ffi_planes.as_ptr(),
                    num_planes,
                    pts_us,
                    err_buf.as_mut_ptr().cast(),
                    ERR_CAP as u32,
                )
            };
            if ret < 0 {
                return Err(err_from_buf(&err_buf, "failed to push memory frame"));
            }
            Ok(())
        }

        #[expect(unsafe_code, reason = "Submit DMA-BUF descriptor to libav_shim.c")]
        fn push_dmabuf_frame(&mut self, frame: &DmaBufFrame, pts_us: i64) -> Result<(), String> {
            let raw = KylverRecDmaBufFrame {
                fds: frame.fds,
                offsets: frame.offsets,
                strides: frame.strides,
                num_planes: frame.num_planes,
                drm_fourcc: frame.drm_fourcc,
                modifier: frame.modifier,
                total_size: frame.total_size,
                pts_us,
            };
            let mut err_buf = [0u8; ERR_CAP];
            // SAFETY: self.ctx is valid, raw holds caller-owned valid fds dup'd inside libav_shim.c,
            // and err_buf holds ERR_CAP writable bytes.
            let ret = unsafe {
                kylver_rec_push_dmabuf_frame(
                    self.ctx.as_ptr(),
                    &raw,
                    err_buf.as_mut_ptr().cast(),
                    ERR_CAP as u32,
                )
            };
            if ret < 0 {
                return Err(err_from_buf(&err_buf, "failed to push DMA-BUF frame"));
            }
            Ok(())
        }

        #[expect(unsafe_code, reason = "Submit stereo F32LE PCM audio to libav_shim.c")]
        fn push_audio_f32le(
            &mut self,
            samples: &[f32],
            num_frames: u32,
            pts_us: i64,
            drift_compensation_samples: i32,
        ) -> Result<(), String> {
            if samples.len() < (num_frames as usize).saturating_mul(2) {
                return Err("audio sample buffer shorter than num_frames * 2".to_owned());
            }
            let mut err_buf = [0u8; ERR_CAP];
            // SAFETY: self.ctx is valid, samples contains at least num_frames * 2 floats,
            // and err_buf holds ERR_CAP writable bytes.
            let ret = unsafe {
                kylver_rec_push_audio_f32le(
                    self.ctx.as_ptr(),
                    samples.as_ptr(),
                    num_frames,
                    pts_us,
                    drift_compensation_samples,
                    err_buf.as_mut_ptr().cast(),
                    ERR_CAP as u32,
                )
            };
            if ret < 0 {
                return Err(err_from_buf(&err_buf, "failed to push audio samples"));
            }
            Ok(())
        }

        #[expect(unsafe_code, reason = "Emit idle heartbeat frame via libav_shim.c")]
        fn flush_heartbeat(&mut self, pts_us: i64) -> Result<(), String> {
            let mut err_buf = [0u8; ERR_CAP];
            // SAFETY: self.ctx is valid and err_buf holds ERR_CAP writable bytes.
            let ret = unsafe {
                kylver_rec_flush_heartbeat(
                    self.ctx.as_ptr(),
                    pts_us,
                    err_buf.as_mut_ptr().cast(),
                    ERR_CAP as u32,
                )
            };
            if ret < 0 {
                return Err(err_from_buf(&err_buf, "failed to flush heartbeat frame"));
            }
            Ok(())
        }

        #[expect(
            unsafe_code,
            reason = "Flush encoders and write container trailer via libav_shim.c"
        )]
        fn finish(&mut self, final_pts_us: i64) -> Result<(), String> {
            let mut err_buf = [0u8; ERR_CAP];
            // SAFETY: self.ctx is valid and err_buf holds ERR_CAP writable bytes.
            let ret = unsafe {
                kylver_rec_finish(
                    self.ctx.as_ptr(),
                    final_pts_us,
                    err_buf.as_mut_ptr().cast(),
                    ERR_CAP as u32,
                )
            };
            if ret < 0 {
                return Err(err_from_buf(&err_buf, "failed to finalize recording"));
            }
            Ok(())
        }
    }

    #[expect(
        unsafe_code,
        reason = "Release opaque FFmpeg context owned by LibavEncoder"
    )]
    impl Drop for LibavEncoder {
        fn drop(&mut self) {
            // SAFETY: self.ctx was returned by kylver_rec_open and is closed exactly once on Drop.
            unsafe { kylver_rec_close(self.ctx.as_ptr()) };
        }
    }
}
