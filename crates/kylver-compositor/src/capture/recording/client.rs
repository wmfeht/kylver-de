// SPDX-License-Identifier: MIT

use std::{
    io::{self, Read},
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, Stdio},
    ptr::NonNull,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use kylver_gpu::{
    CapturePixelFormat, ClientBufferId, DEFAULT_RECORDING_RING_SLOTS, DRM_FORMAT_MOD_LINEAR,
    DRM_FORMAT_NV12, DRM_FORMAT_P010, DRM_FORMAT_XBGR2101010, DRM_FORMAT_XRGB8888,
    MappedCaptureFrame, PackedRecordingRingPool, PackedRecordingRingSlot, PhysicalRect,
    RecordingRingPool, RecordingRingSlot, VulkanCaptureContext, VulkanHostContext,
};
use kylver_protocol::recorder::{
    MAX_RECORDER_MSG_BYTES, PlaneLayout, RecorderCommand, RecorderEvent, RecorderGpuInfo,
    RecorderProbeResult, RecorderStartConfig, RecordingRingFormat, SlotLayout, send_recorder_msg,
};
use rustix::fs::{MemfdFlags, ftruncate, memfd_create};
use tracing::{debug, warn};

use crate::image_capture::{AsyncCaptureSubmission, CaptureSourcePin};

const RECORDER_BIN_NAME: &str = "kylver-recorder";
const MAX_SLOT_DAMAGE_RECTS: usize = 64;
const GRACEFUL_REAP_TIMEOUT: Duration = Duration::from_secs(5);
const FORCED_REAP_TIMEOUT: Duration = Duration::from_secs(1);
const HEADER_LEN: usize = 4;

static NEXT_RECORDING_BUFFER_ID: AtomicU64 = AtomicU64::new(0xC000_0000_0000_0001);

pub(crate) fn allocate_recording_buffer_id() -> ClientBufferId {
    ClientBufferId(NEXT_RECORDING_BUFFER_ID.fetch_add(1, Ordering::Relaxed))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecordingGpuContext {
    pub render_node_path: Option<PathBuf>,
    pub is_nvidia: bool,
    pub is_software: bool,
    pub allow_nvenc: bool,
}

impl RecordingGpuContext {
    #[must_use]
    pub const fn should_probe_nvenc(&self) -> bool {
        self.is_nvidia || self.allow_nvenc
    }

    #[must_use]
    pub fn vaapi_device_path(&self) -> Option<&Path> {
        if self.is_software {
            return None;
        }
        self.render_node_path.as_deref()
    }

    #[must_use]
    pub fn to_recorder_gpu_info(&self) -> RecorderGpuInfo {
        RecorderGpuInfo {
            render_node_path: self
                .render_node_path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            is_nvidia: self.is_nvidia,
            is_software: self.is_software,
        }
    }
}

#[cfg(test)]
#[must_use]
pub fn is_vaapi_encoder(encoder: &str) -> bool {
    matches!(encoder, "h264_vaapi" | "hevc_vaapi" | "av1_vaapi")
}

#[must_use]
pub fn is_hardware_encoder(encoder: &str) -> bool {
    encoder.ends_with("_vaapi") || encoder.ends_with("_vulkan") || encoder.ends_with("_nvenc")
}

#[must_use]
pub const fn software_fallback_for_encoder(is_hdr10: bool) -> &'static str {
    if is_hdr10 { "libx265" } else { "libx264" }
}

#[must_use]
pub(crate) fn resolve_recorder_binary() -> PathBuf {
    let env_override = std::env::var("KYLVER_RECORDER_BIN").ok();
    let current_exe = std::env::current_exe().ok();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    resolve_recorder_binary_with(
        env_override.as_deref(),
        current_exe.as_deref(),
        home.as_deref(),
    )
}

#[must_use]
pub(crate) fn resolve_recorder_binary_with(
    env_override: Option<&str>,
    current_exe: Option<&Path>,
    home: Option<&Path>,
) -> PathBuf {
    let env_bin = env_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Path::new);
    crate::shell_protocol::resolve_companion_binary_with(
        RECORDER_BIN_NAME,
        env_bin,
        current_exe,
        home,
        false,
    )
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum ProbeState {
    #[default]
    Pending,
    Ready(RecorderProbeResult),
    Failed(String),
}

pub(crate) fn spawn_recorder_probe(
    gpu: RecordingGpuContext,
    generation: u64,
) -> mpsc::Receiver<(u64, Result<RecorderProbeResult, String>)> {
    let (tx, rx) = mpsc::channel();
    let res = thread::Builder::new()
        .name("kylver-rec-probe".to_owned())
        .spawn(move || {
            let outcome = run_recorder_probe(&gpu);
            let _ = tx.send((generation, outcome));
        });
    if let Err(err) = res {
        warn!(error = %err, "failed to spawn kylver-recorder probe thread");
    }
    rx
}

fn append_gpu_cli_args(cmd: &mut std::process::Command, gpu: &RecordingGpuContext) {
    if let Some(ref node) = gpu.render_node_path {
        cmd.arg("--render-node").arg(node);
    }
    if gpu.is_nvidia {
        cmd.arg("--nvidia");
    }
    if gpu.is_software {
        cmd.arg("--software");
    }
}

fn run_recorder_probe(gpu: &RecordingGpuContext) -> Result<RecorderProbeResult, String> {
    let binary = resolve_recorder_binary();
    let mut cmd = crate::rlimit::command(&binary);
    cmd.arg("--probe")
        .env_remove("WAYLAND_SOCKET")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    append_gpu_cli_args(&mut cmd, gpu);
    let output = cmd
        .output()
        .map_err(|err| format!("failed to run {} --probe: {err}", binary.display()))?;
    if !output.status.success() {
        return Err(format!(
            "kylver-recorder --probe exited with {}",
            output.status
        ));
    }
    serde_json::from_slice::<RecorderProbeResult>(&output.stdout)
        .map_err(|err| format!("invalid kylver-recorder --probe JSON: {err}"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedEncoderPlan {
    pub(crate) encoder: String,
    pub(crate) is_hdr10: bool,
    pub(crate) ring_format: RecordingRingFormat,
    pub(crate) fallback_notice: Option<String>,
    pub(crate) awaiting_probe: bool,
}

#[must_use]
pub(crate) fn select_encoder_plan(
    probe_state: &ProbeState,
    want_hdr10: bool,
    hw_sdr_failed: bool,
    hw_hdr10_failed: bool,
) -> ResolvedEncoderPlan {
    match probe_state {
        ProbeState::Pending => ResolvedEncoderPlan {
            encoder: "auto".to_owned(),
            is_hdr10: want_hdr10,
            ring_format: RecordingRingFormat::Auto,
            fallback_notice: None,
            awaiting_probe: true,
        },
        ProbeState::Failed(err) => {
            let enc = software_fallback_for_encoder(want_hdr10);
            ResolvedEncoderPlan {
                encoder: enc.to_owned(),
                is_hdr10: want_hdr10,
                ring_format: memfd_format_for_hdr(want_hdr10),
                fallback_notice: Some(format!(
                    "Encoder probe unavailable ({err}); using software encoder {enc}"
                )),
                awaiting_probe: false,
            }
        }
        ProbeState::Ready(probe) => {
            select_plan_from_probe(probe, want_hdr10, hw_sdr_failed, hw_hdr10_failed)
        }
    }
}

fn select_plan_from_probe(
    probe: &RecorderProbeResult,
    want_hdr10: bool,
    hw_sdr_failed: bool,
    hw_hdr10_failed: bool,
) -> ResolvedEncoderPlan {
    if want_hdr10 {
        if !hw_hdr10_failed && let Some(ref enc) = probe.hdr10_encoder {
            let ring_format = probe
                .hdr10_ring_format
                .unwrap_or_else(|| default_ring_for_encoder(enc, true));
            return ResolvedEncoderPlan {
                encoder: enc.clone(),
                is_hdr10: true,
                ring_format,
                fallback_notice: probe.fallback_notice.clone(),
                awaiting_probe: false,
            };
        }
        if hw_hdr10_failed {
            return ResolvedEncoderPlan {
                encoder: "libx265".to_owned(),
                is_hdr10: true,
                ring_format: RecordingRingFormat::MemFdXbgr2101010,
                fallback_notice: None,
                awaiting_probe: false,
            };
        }
        let sdr_enc = if hw_sdr_failed && is_hardware_encoder(&probe.sdr_encoder) {
            "libx264".to_owned()
        } else {
            probe.sdr_encoder.clone()
        };
        let sdr_ring = if sdr_enc == "libx264" {
            RecordingRingFormat::MemFdAbgr8888
        } else {
            probe.sdr_ring_format
        };
        let msg = format!("No 10-bit HDR encoder available; falling back to SDR H.264 ({sdr_enc})");
        return ResolvedEncoderPlan {
            encoder: sdr_enc,
            is_hdr10: false,
            ring_format: sdr_ring,
            fallback_notice: Some(msg),
            awaiting_probe: false,
        };
    }

    if hw_sdr_failed && is_hardware_encoder(&probe.sdr_encoder) {
        return ResolvedEncoderPlan {
            encoder: "libx264".to_owned(),
            is_hdr10: false,
            ring_format: RecordingRingFormat::MemFdAbgr8888,
            fallback_notice: None,
            awaiting_probe: false,
        };
    }
    ResolvedEncoderPlan {
        encoder: probe.sdr_encoder.clone(),
        is_hdr10: false,
        ring_format: probe.sdr_ring_format,
        fallback_notice: probe.fallback_notice.clone(),
        awaiting_probe: false,
    }
}

const fn memfd_format_for_hdr(is_hdr10: bool) -> RecordingRingFormat {
    if is_hdr10 {
        RecordingRingFormat::MemFdXbgr2101010
    } else {
        RecordingRingFormat::MemFdAbgr8888
    }
}

fn default_ring_for_encoder(encoder: &str, is_hdr10: bool) -> RecordingRingFormat {
    if is_hardware_encoder(encoder) {
        if is_hdr10 {
            RecordingRingFormat::P010
        } else {
            RecordingRingFormat::Nv12
        }
    } else {
        memfd_format_for_hdr(is_hdr10)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SlotDamage {
    UnknownFull,
    Rects(Vec<PhysicalRect>),
}

impl SlotDamage {
    fn mark_unknown_full(&mut self) {
        *self = Self::UnknownFull;
    }

    fn push_rects(&mut self, incoming: &[PhysicalRect]) {
        if incoming.is_empty() {
            return;
        }
        let Self::Rects(existing) = self else {
            return;
        };
        if existing.len().saturating_add(incoming.len()) > MAX_SLOT_DAMAGE_RECTS {
            *self = Self::UnknownFull;
            return;
        }
        existing.extend_from_slice(incoming);
    }
}

pub(crate) struct MemFdRingSlot {
    fd: OwnedFd,
    ptr: NonNull<u8>,
    len: usize,
    width: u32,
    height: u32,
    stride: u32,
}

#[expect(
    unsafe_code,
    reason = "MemFdRingSlot owns a unique mmap region that can safely move across threads"
)]
// SAFETY: `MemFdRingSlot` owns a unique `mmap` mapping created from its owned `memfd`,
// never aliased by other Rust references; only the owning compositor thread writes to it
// while `slot_busy[idx]` is `false`.
unsafe impl Send for MemFdRingSlot {}

impl std::fmt::Debug for MemFdRingSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemFdRingSlot")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("stride", &self.stride)
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

impl MemFdRingSlot {
    #[expect(
        unsafe_code,
        reason = "mapping a compositor-owned memfd recording ring slot requires unsafe libc::mmap"
    )]
    pub(crate) fn allocate(width: u32, height: u32) -> Result<Self, String> {
        let stride = width
            .checked_mul(4)
            .ok_or_else(|| "memfd recording ring stride overflow".to_owned())?;
        let len = (stride as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| "memfd recording ring byte size overflow".to_owned())?;
        if len == 0 {
            return Err("memfd recording ring dimensions must be non-zero".to_owned());
        }
        let fd = memfd_create(c"kylver-rec-ring", MemfdFlags::CLOEXEC)
            .map_err(|err| format!("memfd_create failed: {err}"))?;
        ftruncate(&fd, len as u64).map_err(|err| format!("ftruncate(memfd) failed: {err}"))?;
        // SAFETY: `fd` is a valid owned memfd truncated to `len > 0` bytes.
        let mapped = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if mapped == libc::MAP_FAILED {
            return Err(format!(
                "mmap(memfd) failed: {}",
                io::Error::last_os_error()
            ));
        }
        let ptr = NonNull::new(mapped.cast::<u8>())
            .ok_or_else(|| "mmap(memfd) returned null pointer".to_owned())?;
        Ok(Self {
            fd,
            ptr,
            len,
            width,
            height,
            stride,
        })
    }

    pub(crate) fn layout(&self) -> SlotLayout {
        SlotLayout {
            planes: vec![PlaneLayout {
                offset: 0,
                stride: self.stride,
                size: u32::try_from(self.len).unwrap_or(u32::MAX),
            }],
            modifier: DRM_FORMAT_MOD_LINEAR,
        }
    }

    pub(crate) fn dup_fd(&self) -> Result<OwnedFd, String> {
        rustix::io::fcntl_dupfd_cloexec(self.fd.as_fd(), 0)
            .map_err(|err| format!("dup memfd recording slot failed: {err}"))
    }

    #[expect(
        unsafe_code,
        reason = "writing captured pixels straight into the mapped memfd ring slice requires unsafe slice::from_raw_parts_mut"
    )]
    pub(crate) fn copy_from_mapped_frame(
        &mut self,
        frame: &MappedCaptureFrame<'_>,
        is_hdr10: bool,
    ) -> Result<(), String> {
        // SAFETY: `self.ptr` points to a valid MAP_SHARED mapping of length `self.len` owned
        // exclusively by this slot while idle.
        let dst = unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) };
        copy_mapped_frame_to_slice(frame, (self.width, self.height), self.stride, is_hdr10, dst)
    }

    #[cfg(test)]
    #[expect(
        unsafe_code,
        reason = "inspecting mapped memfd bytes in unit tests requires unsafe slice::from_raw_parts"
    )]
    pub(crate) fn as_slice(&self) -> &[u8] {
        // SAFETY: `self.ptr` points to a live mapping of length `self.len`.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl Drop for MemFdRingSlot {
    #[expect(
        unsafe_code,
        reason = "unmapping a memfd recording ring slot requires unsafe libc::munmap"
    )]
    fn drop(&mut self) {
        // SAFETY: `self.ptr` and `self.len` came from a successful `libc::mmap` call.
        let _ = unsafe { libc::munmap(self.ptr.as_ptr().cast(), self.len) };
    }
}

pub(crate) fn copy_mapped_frame_to_slice(
    frame: &MappedCaptureFrame<'_>,
    (expected_w, expected_h): (u32, u32),
    dst_stride: u32,
    is_hdr10: bool,
    dst: &mut [u8],
) -> Result<(), String> {
    let format_matches = if is_hdr10 {
        frame.pixel_format == CapturePixelFormat::Rgb10a2Raw
    } else {
        frame.pixel_format != CapturePixelFormat::Rgb10a2Raw
    };
    if !format_matches {
        return Err("mapped capture pixel format does not match recording ring".to_owned());
    }
    if frame.width != expected_w || frame.height != expected_h {
        return Err("mapped capture dimensions do not match recording ring".to_owned());
    }
    let row_bytes = (expected_w as usize)
        .checked_mul(4)
        .ok_or_else(|| "mapped capture row bytes overflow".to_owned())?;
    let src_stride = frame.padded_bytes_per_row as usize;
    let dst_row_stride = dst_stride as usize;
    if src_stride < row_bytes || dst_row_stride < row_bytes {
        return Err("mapped capture stride smaller than row bytes".to_owned());
    }
    let src_needed = (expected_h.saturating_sub(1) as usize)
        .checked_mul(src_stride)
        .and_then(|o| o.checked_add(row_bytes))
        .ok_or_else(|| "mapped capture source length overflow".to_owned())?;
    let dst_needed = (expected_h.saturating_sub(1) as usize)
        .checked_mul(dst_row_stride)
        .and_then(|o| o.checked_add(row_bytes))
        .ok_or_else(|| "mapped capture destination length overflow".to_owned())?;
    if frame.data.len() < src_needed || dst.len() < dst_needed {
        return Err("mapped capture slice smaller than required frame bytes".to_owned());
    }

    for row in 0..(expected_h as usize) {
        let src_start = row * src_stride;
        let dst_start = row * dst_row_stride;
        let src_row = &frame.data[src_start..src_start + row_bytes];
        let dst_row = &mut dst[dst_start..dst_start + row_bytes];
        match frame.pixel_format {
            CapturePixelFormat::Rgba8Opaque => {
                dst_row.copy_from_slice(src_row);
                for px in dst_row.as_chunks_mut::<4>().0 {
                    px[3] = u8::MAX;
                }
            }
            CapturePixelFormat::Bgra8ToRgba8Opaque => {
                for (src_px, dst_px) in src_row
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
                {
                    dst_px[0] = src_px[2];
                    dst_px[1] = src_px[1];
                    dst_px[2] = src_px[0];
                    dst_px[3] = u8::MAX;
                }
            }
            // Verbatim copy: byte 3 contains the upper 6 bits of Blue in X2BGR10LE.
            CapturePixelFormat::Rgb10a2Raw => {
                dst_row.copy_from_slice(src_row);
            }
        }
    }
    Ok(())
}

pub(crate) struct PendingRingSubmit {
    pub(crate) slot_idx: u32,
    pub(crate) release_sync_fd: Option<OwnedFd>,
    pub(crate) submission: Option<AsyncCaptureSubmission>,
    pub(crate) planar_pin: Option<Arc<RecordingRingSlot>>,
    pub(crate) packed_pin: Option<Arc<PackedRecordingRingSlot>>,
    pub(crate) source_pin: Option<CaptureSourcePin>,
}

pub(crate) struct RetiredRecordingPin {
    pub(crate) sync_fd: OwnedFd,
    pub(crate) source_pin: Option<CaptureSourcePin>,
    pub(crate) submission: Option<AsyncCaptureSubmission>,
    pub(crate) planar_pin: Option<Arc<RecordingRingSlot>>,
    pub(crate) packed_pin: Option<Arc<PackedRecordingRingSlot>>,
}

impl PendingRingSubmit {
    fn into_retired(mut self) -> Option<RetiredRecordingPin> {
        let sync_fd = self.release_sync_fd.take().or_else(|| {
            self.submission
                .as_mut()
                .and_then(AsyncCaptureSubmission::take_release_sync_fd)
        })?;
        Some(RetiredRecordingPin {
            sync_fd,
            source_pin: self.source_pin,
            submission: self.submission,
            planar_pin: self.planar_pin,
            packed_pin: self.packed_pin,
        })
    }
}

pub(crate) enum RecordingRingBackend {
    PendingAuto,
    Headless,
    PlanarDmabuf {
        pool: RecordingRingPool,
        slot_buffer_ids: Vec<ClientBufferId>,
    },
    PackedDmabuf {
        pool: PackedRecordingRingPool,
        slot_buffer_ids: Vec<ClientBufferId>,
    },
    MemFd {
        slots: Vec<MemFdRingSlot>,
    },
}

pub(crate) struct RecordingRingState {
    pub(crate) format: RecordingRingFormat,
    pub(crate) backend: RecordingRingBackend,
    pub(crate) slot_busy: Vec<bool>,
    pub(crate) slot_damage: Vec<SlotDamage>,
    pub(crate) next_cursor: usize,
    pub(crate) pending_damage: bool,
    pub(crate) next_seq: u64,
    pub(crate) in_flight_submits: Vec<PendingRingSubmit>,
}

impl RecordingRingState {
    #[must_use]
    pub(crate) fn pending_auto() -> Self {
        Self {
            format: RecordingRingFormat::Auto,
            backend: RecordingRingBackend::PendingAuto,
            slot_busy: Vec::new(),
            slot_damage: Vec::new(),
            next_cursor: 0,
            pending_damage: true,
            next_seq: 1,
            in_flight_submits: Vec::new(),
        }
    }

    #[must_use]
    pub(crate) fn headless() -> Self {
        let count = DEFAULT_RECORDING_RING_SLOTS;
        Self {
            format: RecordingRingFormat::Auto,
            backend: RecordingRingBackend::Headless,
            slot_busy: vec![false; count],
            slot_damage: vec![SlotDamage::UnknownFull; count],
            next_cursor: 0,
            pending_damage: true,
            next_seq: 1,
            in_flight_submits: Vec::new(),
        }
    }

    pub(crate) fn allocate_memfd(width: u32, height: u32, is_hdr10: bool) -> Result<Self, String> {
        let count = DEFAULT_RECORDING_RING_SLOTS;
        let mut slots = Vec::with_capacity(count);
        for _ in 0..count {
            slots.push(MemFdRingSlot::allocate(width, height)?);
        }
        Ok(Self {
            format: memfd_format_for_hdr(is_hdr10),
            backend: RecordingRingBackend::MemFd { slots },
            slot_busy: vec![false; count],
            slot_damage: vec![SlotDamage::UnknownFull; count],
            next_cursor: 0,
            pending_damage: true,
            next_seq: 1,
            in_flight_submits: Vec::new(),
        })
    }

    pub(crate) fn allocate_best(
        requested: RecordingRingFormat,
        (width, height): (u32, u32),
        is_hdr10: bool,
        include_cursor: bool,
        capture_ctx: Option<&VulkanCaptureContext>,
        host_ctx: Option<&VulkanHostContext>,
    ) -> Result<Self, String> {
        if requested.is_memfd() {
            return Self::allocate_memfd(width, height, is_hdr10);
        }
        let even_dims = width.is_multiple_of(2) && height.is_multiple_of(2);
        // Planar fused compute currently binds a dummy cursor, so cursor-inclusive recordings use
        // PackedDmabuf or MemFd until cursor upload lands in VulkanCaptureContext.
        if (requested.is_planar() || requested == RecordingRingFormat::Auto)
            && !include_cursor
            && even_dims
            && let Some(cctx) = capture_ctx
        {
            let fourcc = if is_hdr10 {
                DRM_FORMAT_P010
            } else {
                DRM_FORMAT_NV12
            };
            match cctx.allocate_recording_ring(
                (width, height),
                fourcc,
                DRM_FORMAT_MOD_LINEAR,
                DEFAULT_RECORDING_RING_SLOTS,
            ) {
                Ok(pool) => {
                    let count = pool.len();
                    let slot_buffer_ids =
                        (0..count).map(|_| allocate_recording_buffer_id()).collect();
                    return Ok(Self {
                        format: if is_hdr10 {
                            RecordingRingFormat::P010
                        } else {
                            RecordingRingFormat::Nv12
                        },
                        backend: RecordingRingBackend::PlanarDmabuf {
                            pool,
                            slot_buffer_ids,
                        },
                        slot_busy: vec![false; count],
                        slot_damage: vec![SlotDamage::UnknownFull; count],
                        next_cursor: 0,
                        pending_damage: true,
                        next_seq: 1,
                        in_flight_submits: Vec::new(),
                    });
                }
                Err(err) => {
                    debug!(error = %err, "planar recording ring unavailable; falling back to packed DMA-BUF ring");
                }
            }
        }
        if let Some(hctx) = host_ctx.filter(|c| c.supports_dmabuf_export()) {
            let fourcc = if is_hdr10 {
                DRM_FORMAT_XBGR2101010
            } else {
                DRM_FORMAT_XRGB8888
            };
            match PackedRecordingRingPool::allocate_default(hctx, (width, height), fourcc) {
                Ok(pool) => {
                    let count = pool.len();
                    let slot_buffer_ids =
                        (0..count).map(|_| allocate_recording_buffer_id()).collect();
                    return Ok(Self {
                        format: if is_hdr10 {
                            RecordingRingFormat::Xbgr2101010
                        } else {
                            RecordingRingFormat::Xrgb8888
                        },
                        backend: RecordingRingBackend::PackedDmabuf {
                            pool,
                            slot_buffer_ids,
                        },
                        slot_busy: vec![false; count],
                        slot_damage: vec![SlotDamage::UnknownFull; count],
                        next_cursor: 0,
                        pending_damage: true,
                        next_seq: 1,
                        in_flight_submits: Vec::new(),
                    });
                }
                Err(err) => {
                    debug!(error = %err, "packed DMA-BUF recording ring unavailable; falling back to MemFd ring");
                }
            }
        }
        Self::allocate_memfd(width, height, is_hdr10)
    }

    pub(crate) fn slot_layouts_and_fds(&self) -> Result<(Vec<SlotLayout>, Vec<OwnedFd>), String> {
        match &self.backend {
            RecordingRingBackend::PendingAuto | RecordingRingBackend::Headless => {
                Ok((Vec::new(), Vec::new()))
            }
            RecordingRingBackend::PlanarDmabuf { pool, .. } => {
                let mut layouts = Vec::with_capacity(pool.len());
                let mut fds = Vec::with_capacity(pool.len());
                for idx in 0..pool.len() {
                    let slot = pool
                        .slot_arc(idx)
                        .ok_or_else(|| "missing planar ring slot".to_owned())?;
                    let exported = slot
                        .export_dmabuf()
                        .map_err(|err| format!("export planar ring slot {idx}: {err}"))?;
                    let planes = exported
                        .planes
                        .iter()
                        .map(|p| PlaneLayout {
                            offset: u32::try_from(p.offset).unwrap_or(0),
                            stride: p.stride,
                            size: u32::try_from(p.size).unwrap_or(0),
                        })
                        .collect();
                    layouts.push(SlotLayout {
                        planes,
                        modifier: exported.modifier,
                    });
                    fds.push(exported.fd);
                }
                Ok((layouts, fds))
            }
            RecordingRingBackend::PackedDmabuf { pool, .. } => {
                let mut layouts = Vec::with_capacity(pool.len());
                let mut fds = Vec::with_capacity(pool.len());
                for idx in 0..pool.len() {
                    let slot = pool
                        .slot_arc(idx)
                        .ok_or_else(|| "missing packed ring slot".to_owned())?;
                    let exported = slot
                        .export_dmabuf()
                        .map_err(|err| format!("export packed ring slot {idx}: {err}"))?;
                    let size = exported.stride.saturating_mul(exported.height);
                    layouts.push(SlotLayout {
                        planes: vec![PlaneLayout {
                            offset: exported.offset,
                            stride: exported.stride,
                            size,
                        }],
                        modifier: exported.modifier,
                    });
                    fds.push(exported.fd);
                }
                Ok((layouts, fds))
            }
            RecordingRingBackend::MemFd { slots } => {
                let mut layouts = Vec::with_capacity(slots.len());
                let mut fds = Vec::with_capacity(slots.len());
                for slot in slots {
                    layouts.push(slot.layout());
                    fds.push(slot.dup_fd()?);
                }
                Ok((layouts, fds))
            }
        }
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn is_dmabuf(&self) -> bool {
        matches!(
            self.backend,
            RecordingRingBackend::PlanarDmabuf { .. } | RecordingRingBackend::PackedDmabuf { .. }
        )
    }

    #[must_use]
    pub(crate) fn is_planar(&self) -> bool {
        matches!(self.backend, RecordingRingBackend::PlanarDmabuf { .. })
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn is_memfd(&self) -> bool {
        matches!(self.backend, RecordingRingBackend::MemFd { .. })
    }

    #[must_use]
    pub(crate) fn acquire_idle_slot(&mut self) -> Option<usize> {
        let len = self.slot_busy.len();
        if len == 0 {
            return None;
        }
        for offset in 0..len {
            let idx = (self.next_cursor + offset) % len;
            if !self.slot_busy[idx] {
                self.next_cursor = (idx + 1) % len;
                return Some(idx);
            }
        }
        None
    }

    pub(crate) fn mark_slot_submitted(&mut self, slot_idx: usize) {
        if let Some(busy) = self.slot_busy.get_mut(slot_idx) {
            *busy = true;
        }
        if let Some(dmg) = self.slot_damage.get_mut(slot_idx) {
            *dmg = SlotDamage::Rects(Vec::new());
        }
        self.pending_damage = false;
        self.next_seq = self.next_seq.saturating_add(1).max(1);
    }

    pub(crate) fn release_slot(&mut self, slot_idx: usize) -> Option<PendingRingSubmit> {
        if let Some(busy) = self.slot_busy.get_mut(slot_idx) {
            *busy = false;
        }
        let pos = self
            .in_flight_submits
            .iter()
            .position(|entry| entry.slot_idx as usize == slot_idx)?;
        Some(self.in_flight_submits.swap_remove(pos))
    }

    pub(crate) fn mark_full_damage(&mut self) {
        self.pending_damage = true;
        for dmg in &mut self.slot_damage {
            dmg.mark_unknown_full();
        }
    }

    pub(crate) fn mark_damage_rects(&mut self, rects: &[PhysicalRect]) {
        if rects.is_empty() {
            return;
        }
        self.pending_damage = true;
        for dmg in &mut self.slot_damage {
            dmg.push_rects(rects);
        }
    }

    pub(crate) fn slot_damage(&self, slot_idx: usize) -> &SlotDamage {
        self.slot_damage
            .get(slot_idx)
            .unwrap_or(&SlotDamage::UnknownFull)
    }

    pub(crate) fn retire(
        mut self,
        drop_gpu_immediately: bool,
    ) -> (Vec<RetiredRecordingPin>, Vec<ClientBufferId>) {
        let evicted_ids = match &mut self.backend {
            RecordingRingBackend::PlanarDmabuf {
                pool,
                slot_buffer_ids,
            } => {
                pool.clear();
                std::mem::take(slot_buffer_ids)
            }
            RecordingRingBackend::PackedDmabuf {
                pool,
                slot_buffer_ids,
            } => {
                pool.clear();
                std::mem::take(slot_buffer_ids)
            }
            RecordingRingBackend::MemFd { slots } => {
                slots.clear();
                Vec::new()
            }
            RecordingRingBackend::PendingAuto | RecordingRingBackend::Headless => Vec::new(),
        };
        if drop_gpu_immediately {
            self.in_flight_submits.clear();
            return (Vec::new(), evicted_ids);
        }
        let retired = self
            .in_flight_submits
            .drain(..)
            .filter_map(PendingRingSubmit::into_retired)
            .collect();
        (retired, evicted_ids)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RecorderHandshake {
    AwaitingReadyForAuto { preferred_encoder: Option<String> },
    AwaitingReadyDirect,
    Streaming,
}

#[derive(Debug, Default)]
pub(crate) struct RecorderPollOutcome {
    pub(crate) events: Vec<RecorderEvent>,
    pub(crate) disconnected: Option<String>,
}

pub(crate) struct RecorderClient {
    stream: Option<UnixStream>,
    calloop_fd: Option<OwnedFd>,
    child: Option<Child>,
    rx_buf: Vec<u8>,
    pub(crate) handshake: RecorderHandshake,
}

impl RecorderClient {
    pub(crate) fn spawn(
        config: &RecorderStartConfig,
        slot_fds: &[OwnedFd],
        handshake: RecorderHandshake,
    ) -> Result<Self, String> {
        let (parent_stream, child_stream) =
            UnixStream::pair().map_err(|err| format!("UnixStream::pair failed: {err}"))?;
        parent_stream
            .set_nonblocking(true)
            .map_err(|err| format!("failed to set recorder IPC non-blocking: {err}"))?;
        let child_fd = child_stream.as_raw_fd();
        let binary = resolve_recorder_binary();
        let mut cmd = crate::rlimit::command(&binary);
        cmd.arg("--ipc-fd")
            .arg(child_fd.to_string())
            .env_remove("WAYLAND_SOCKET")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        if let Some(ref node) = config.gpu.render_node_path {
            cmd.arg("--render-node").arg(node);
        }
        if config.gpu.is_nvidia {
            cmd.arg("--nvidia");
        }
        if config.gpu.is_software {
            cmd.arg("--software");
        }
        clear_cloexec_pre_exec(&mut cmd, child_fd);
        let child = cmd
            .spawn()
            .map_err(|err| format!("failed to spawn {}: {err}", binary.display()))?;
        drop(child_stream);

        let calloop_fd = rustix::io::fcntl_dupfd_cloexec(parent_stream.as_fd(), 0)
            .map_err(|err| format!("dup recorder IPC fd for calloop failed: {err}"))?;
        let client = Self {
            stream: Some(parent_stream),
            calloop_fd: Some(calloop_fd),
            child: Some(child),
            rx_buf: Vec::with_capacity(512),
            handshake,
        };
        let borrowed: Vec<BorrowedFd<'_>> = slot_fds.iter().map(AsFd::as_fd).collect();
        if let Err(err) = client.send_cmd(&RecorderCommand::Start(config.clone()), &borrowed) {
            client.shutdown_and_reap(None);
            return Err(err);
        }
        Ok(client)
    }

    pub(crate) fn take_calloop_fd(&mut self) -> Option<OwnedFd> {
        self.calloop_fd.take()
    }

    pub(crate) fn send_attach_slots(
        &self,
        ring_format: RecordingRingFormat,
        slots: Vec<SlotLayout>,
        slot_fds: &[OwnedFd],
    ) -> Result<(), String> {
        let borrowed: Vec<BorrowedFd<'_>> = slot_fds.iter().map(AsFd::as_fd).collect();
        self.send_cmd(
            &RecorderCommand::AttachSlots { ring_format, slots },
            &borrowed,
        )
    }

    pub(crate) fn send_frame(
        &self,
        slot_idx: u32,
        pts_ns: u64,
        seq: u64,
        acquire_sync_fd: Option<BorrowedFd<'_>>,
    ) -> Result<(), String> {
        let mut fd_buf = Vec::with_capacity(1);
        if let Some(fd) = acquire_sync_fd {
            fd_buf.push(fd);
        }
        self.send_cmd(
            &RecorderCommand::Frame {
                slot_idx,
                pts_ns,
                seq,
            },
            &fd_buf,
        )
    }

    fn send_cmd(&self, cmd: &RecorderCommand, fds: &[BorrowedFd<'_>]) -> Result<(), String> {
        let Some(stream) = self.stream.as_ref() else {
            return Err("kylver-recorder IPC stream is closed".to_owned());
        };
        send_recorder_msg(stream, cmd, fds)
            .map_err(|err| format!("recorder IPC send failed: {err}"))
    }

    pub(crate) fn poll_events(&mut self) -> RecorderPollOutcome {
        let mut out = RecorderPollOutcome::default();
        let Some(stream) = self.stream.as_mut() else {
            out.disconnected = Some("kylver-recorder IPC stream closed".to_owned());
            return out;
        };
        let mut scratch = [0u8; 4096];
        loop {
            match stream.read(&mut scratch) {
                Ok(0) => {
                    out.disconnected = Some("kylver-recorder exited unexpectedly (EOF)".to_owned());
                    break;
                }
                Ok(n) => {
                    self.rx_buf.extend_from_slice(&scratch[..n]);
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    out.disconnected = Some(format!("kylver-recorder IPC read error: {err}"));
                    break;
                }
            }
        }
        while self.rx_buf.len() >= HEADER_LEN {
            let len = u32::from_le_bytes([
                self.rx_buf[0],
                self.rx_buf[1],
                self.rx_buf[2],
                self.rx_buf[3],
            ]) as usize;
            if len == 0 || len > MAX_RECORDER_MSG_BYTES {
                out.disconnected = Some(format!("invalid kylver-recorder message size {len}"));
                self.rx_buf.clear();
                break;
            }
            if self.rx_buf.len() < HEADER_LEN + len {
                break;
            }
            let payload = &self.rx_buf[HEADER_LEN..HEADER_LEN + len];
            match serde_json::from_slice::<RecorderEvent>(payload) {
                Ok(ev) => out.events.push(ev),
                Err(err) => {
                    out.disconnected = Some(format!("invalid kylver-recorder event JSON: {err}"));
                    self.rx_buf.clear();
                    break;
                }
            }
            self.rx_buf.drain(..HEADER_LEN + len);
        }
        out
    }

    pub(crate) fn shutdown_and_reap(mut self, graceful_final_pts_ns: Option<u64>) {
        if let Some(final_pts_ns) = graceful_final_pts_ns
            && let Some(stream) = self.stream.as_ref()
        {
            let _ = send_recorder_msg(stream, &RecorderCommand::Stop { final_pts_ns }, &[]);
        }
        drop(self.calloop_fd.take());
        drop(self.stream.take());
        if let Some(child) = self.child.take() {
            let timeout = if graceful_final_pts_ns.is_some() {
                GRACEFUL_REAP_TIMEOUT
            } else {
                FORCED_REAP_TIMEOUT
            };
            reap_child_nonblocking(child, timeout);
        }
    }

    #[cfg(test)]
    pub(crate) fn from_stream_and_child_for_test(
        stream: UnixStream,
        child: Option<Child>,
        handshake: RecorderHandshake,
    ) -> Self {
        stream.set_nonblocking(true).expect("set_nonblocking");
        let calloop_fd = rustix::io::fcntl_dupfd_cloexec(stream.as_fd(), 0).ok();
        Self {
            stream: Some(stream),
            calloop_fd,
            child,
            rx_buf: Vec::new(),
            handshake,
        }
    }
}

impl Drop for RecorderClient {
    fn drop(&mut self) {
        drop(self.calloop_fd.take());
        drop(self.stream.take());
        if let Some(child) = self.child.take() {
            reap_child_nonblocking(child, FORCED_REAP_TIMEOUT);
        }
    }
}

fn reap_child_nonblocking(mut child: Child, timeout: Duration) {
    match child.try_wait() {
        Ok(Some(_)) => return,
        Ok(None) => {}
        Err(err) => {
            warn!(error = %err, "waitpid(WNOHANG) failed for kylver-recorder");
            return;
        }
    }
    let shared = std::sync::Arc::new(std::sync::Mutex::new(Some(child)));
    let thread_child = std::sync::Arc::clone(&shared);
    let spawned = thread::Builder::new()
        .name("kylver-rec-reap".to_owned())
        .spawn(move || {
            let child = thread_child.lock().ok().and_then(|mut guard| guard.take());
            if let Some(child) = child {
                wait_with_deadline(child, timeout);
            }
        });
    if spawned.is_err()
        && let Ok(mut guard) = shared.lock()
        && let Some(child) = guard.take()
    {
        wait_with_deadline(child, Duration::ZERO);
    }
}

fn wait_with_deadline(mut child: Child, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            Ok(None) => thread::sleep(Duration::from_millis(10)),
        }
    }
}

#[expect(
    unsafe_code,
    reason = "clearing FD_CLOEXEC on the inherited recorder IPC fd in pre_exec is async-signal-safe and avoids fork races"
)]
fn clear_fd_cloexec(fd: i32) -> io::Result<()> {
    // SAFETY: `F_GETFD` on a valid inherited fd is async-signal-safe and takes no pointers.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if flags & libc::FD_CLOEXEC != 0 {
        // SAFETY: `F_SETFD` on the same inherited fd is async-signal-safe and clears only `FD_CLOEXEC`.
        let rc = unsafe { libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[expect(
    unsafe_code,
    reason = "clearing FD_CLOEXEC on the inherited recorder IPC fd in pre_exec is async-signal-safe and avoids fork races"
)]
fn clear_cloexec_pre_exec(cmd: &mut std::process::Command, fd: i32) {
    // SAFETY: The closure runs in the forked child before `exec`, captures only `fd: i32`,
    // allocates nothing, takes no locks, and calls only async-signal-safe `libc::fcntl`.
    unsafe {
        cmd.pre_exec(move || clear_fd_cloexec(fd));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn write_exec(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(path, "#!/bin/sh\n").expect("write stub");
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod +x");
    }

    #[test]
    fn resolve_recorder_binary_prefers_env_then_local_override_for_system_exe() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let local_override = home.join(".local/bin/kylver-recorder");
        write_exec(&local_override);

        assert_eq!(
            resolve_recorder_binary_with(
                Some(" /custom/kylver-recorder "),
                Some(Path::new("/usr/bin/kylver")),
                Some(&home),
            ),
            PathBuf::from("/custom/kylver-recorder")
        );
        assert_eq!(
            resolve_recorder_binary_with(
                Some("   "),
                Some(Path::new("/usr/bin/kylver")),
                Some(&home),
            ),
            local_override
        );
        assert_eq!(
            resolve_recorder_binary_with(
                None,
                Some(Path::new("/usr/local/bin/kylver")),
                Some(&home)
            ),
            local_override
        );

        let dev_dir = tmp.path().join("target/debug");
        let dev_exe = dev_dir.join("kylver");
        let dev_recorder = dev_dir.join("kylver-recorder");
        write_exec(&dev_exe);
        write_exec(&dev_recorder);
        assert_eq!(
            resolve_recorder_binary_with(None, Some(&dev_exe), Some(&home)),
            dev_recorder
        );
    }

    #[test]
    fn resolve_recorder_binary_ignores_non_executable_local_override() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let local_override = home.join(".local/bin/kylver-recorder");
        fs::create_dir_all(local_override.parent().expect("parent")).expect("mkdir");
        fs::write(&local_override, "not executable").expect("write");
        fs::set_permissions(&local_override, fs::Permissions::from_mode(0o644)).expect("chmod 644");

        assert_eq!(
            resolve_recorder_binary_with(
                None,
                Some(Path::new("/nonexistent/bin/kylver")),
                Some(&home),
            ),
            PathBuf::from(RECORDER_BIN_NAME)
        );
    }
}
