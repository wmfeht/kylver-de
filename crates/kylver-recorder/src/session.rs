// SPDX-License-Identifier: MIT

use std::collections::VecDeque;
use std::fs::File;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use kylver_protocol::ipc::CaptureAudioMode;
use kylver_protocol::recorder::{
    RecorderCommand, RecorderEvent, RecorderGpuInfo, RecorderProtocolError, RecorderStartConfig,
    RecordingRingFormat, SlotLayout, recv_recorder_msg, send_recorder_msg,
};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;
use tracing::{debug, info, warn};

use crate::audio::AudioCaptureHandle;
use crate::encoder_probe::{
    build_probe_result, encoder_backend_name, is_hardware_encoder, probe_capabilities,
    resolve_ring_format, software_fallback_encoder,
};
use crate::libav::{
    self, DmaBufFrame, EncoderOpenConfig, MemMap, MemPlane, RecorderEncoderBackend,
};

pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(2);
const DRAIN_FENCE_TIMEOUT: Duration = Duration::from_millis(250);
const POLL_AUDIO_MS: u64 = 10;
const POLL_IDLE_MS: u64 = 100;

#[derive(Debug, Default)]
pub struct VfrClock {
    origin_pts_ns: Option<u64>,
    last_pts_us: Option<i64>,
}

impl VfrClock {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            origin_pts_ns: None,
            last_pts_us: None,
        }
    }

    pub fn normalize(&mut self, pts_ns: u64) -> i64 {
        let origin = *self.origin_pts_ns.get_or_insert(pts_ns);
        let raw_us = i64::try_from(pts_ns.saturating_sub(origin) / 1_000).unwrap_or(i64::MAX);
        let clamped = match self.last_pts_us {
            Some(prev) if raw_us <= prev => prev.saturating_add(1),
            _ => raw_us,
        };
        self.last_pts_us = Some(clamped);
        clamped
    }

    #[must_use]
    pub fn last_pts_us(&self) -> Option<i64> {
        self.last_pts_us
    }

    #[must_use]
    pub fn final_pts_us(&self, final_pts_ns: u64) -> i64 {
        let Some(origin) = self.origin_pts_ns else {
            return 0;
        };
        let raw_us = i64::try_from(final_pts_ns.saturating_sub(origin) / 1_000).unwrap_or(i64::MAX);
        match self.last_pts_us {
            Some(prev) => raw_us.max(prev),
            None => raw_us,
        }
    }
}

#[derive(Debug)]
pub struct HeartbeatTracker {
    interval: Duration,
    last_activity_at: Instant,
}

impl HeartbeatTracker {
    #[must_use]
    pub fn new(interval: Duration, now: Instant) -> Self {
        Self {
            interval,
            last_activity_at: now,
        }
    }

    #[must_use]
    pub fn should_fire(&self, now: Instant, audio_active: bool, has_frame: bool) -> bool {
        audio_active
            && has_frame
            && now.saturating_duration_since(self.last_activity_at) >= self.interval
    }

    pub fn record_activity(&mut self, now: Instant) {
        self.last_activity_at = now;
    }
}

enum RingSlot {
    MemFd {
        file: File,
        mapping: MemMap,
        layout: SlotLayout,
    },
    DmaBuf {
        fd: OwnedFd,
        layout: SlotLayout,
        drm_fourcc: u32,
        total_size: u64,
    },
}

impl RingSlot {
    fn from_fd(
        fd: OwnedFd,
        layout: SlotLayout,
        ring_format: RecordingRingFormat,
        use_mem_path: bool,
    ) -> Result<Self, String> {
        let total_size = layout
            .total_mapped_bytes()
            .ok_or_else(|| "slot layout byte size overflow".to_owned())?;
        if total_size == 0 {
            return Err("slot layout has zero total bytes".to_owned());
        }
        if use_mem_path {
            let file = File::from(fd);
            let meta_len = file
                .metadata()
                .map_err(|err| format!("stat memfd slot failed: {err}"))?
                .len();
            if meta_len < total_size as u64 {
                return Err(format!(
                    "memfd slot size {meta_len} smaller than layout size {total_size}"
                ));
            }
            let mapping = MemMap::map_readonly(libav::file_fd(&file), total_size)?;
            Ok(Self::MemFd {
                file,
                mapping,
                layout,
            })
        } else {
            let drm_fourcc = ring_format
                .drm_fourcc()
                .ok_or_else(|| "DMA-BUF slot requires a concrete ring format".to_owned())?;
            Ok(Self::DmaBuf {
                fd,
                layout,
                drm_fourcc,
                total_size: total_size as u64,
            })
        }
    }
}

#[derive(Debug)]
struct PendingFrame {
    slot_idx: u32,
    pts_ns: u64,
    acquire_sync_fd: Option<OwnedFd>,
}

fn attach_slots(
    ring_format: RecordingRingFormat,
    layouts: Vec<SlotLayout>,
    fds: Vec<OwnedFd>,
    use_mem_path: bool,
) -> Result<Vec<RingSlot>, String> {
    if ring_format == RecordingRingFormat::Auto {
        return Err("cannot attach ring slots with Auto format".to_owned());
    }
    if layouts.is_empty() {
        return Err("ring slot list must not be empty".to_owned());
    }
    if layouts.len() != fds.len() {
        return Err(format!(
            "slot count mismatch: {} layouts vs {} file descriptors",
            layouts.len(),
            fds.len()
        ));
    }
    let expected_planes = ring_format.plane_count();
    let mut slots = Vec::with_capacity(layouts.len());
    for (layout, fd) in layouts.into_iter().zip(fds) {
        if layout.planes.len() != expected_planes {
            return Err(format!(
                "slot plane count {} does not match {} requirement of {expected_planes}",
                layout.planes.len(),
                ring_format.as_str()
            ));
        }
        slots.push(RingSlot::from_fd(fd, layout, ring_format, use_mem_path)?);
    }
    Ok(slots)
}

fn choose_initial_encoder(
    config: &RecorderStartConfig,
    cli_gpu: &RecorderGpuInfo,
    force_mock: bool,
) -> (String, String, bool, RecordingRingFormat, Option<String>) {
    let effective_gpu = if config.gpu.render_node_path.is_some()
        || config.gpu.is_nvidia
        || config.gpu.is_software
    {
        &config.gpu
    } else {
        cli_gpu
    };
    let caps = probe_capabilities(effective_gpu);
    let probe = build_probe_result(&caps, effective_gpu);
    let (mut encoder, mut fallback) = if config.is_hdr10 {
        match probe.hdr10_encoder {
            Some(enc) => (enc, probe.fallback_notice),
            None => (
                "libx264".to_owned(),
                Some("No HDR10 encoder available; falling back to SDR libx264".to_owned()),
            ),
        }
    } else {
        (probe.sdr_encoder, probe.fallback_notice)
    };
    if let Some(pref) = &config.preferred_encoder
        && !pref.is_empty()
    {
        encoder = pref.clone();
        fallback = None;
    }
    if force_mock {
        let ring = resolve_ring_format(config.ring_format, &encoder, config.is_hdr10);
        return (encoder, "mock".to_owned(), false, ring, fallback);
    }
    if config.ring_format.is_memfd() && is_hardware_encoder(&encoder) {
        encoder = software_fallback_encoder(config.is_hdr10).to_owned();
        fallback = Some(format!(
            "MemFd ring requested; using software encoder {encoder}"
        ));
    }
    let ring = resolve_ring_format(config.ring_format, &encoder, config.is_hdr10);
    let backend = encoder_backend_name(&encoder).to_owned();
    let zero_copy = is_hardware_encoder(&encoder) && !ring.is_memfd();
    (encoder, backend, zero_copy, ring, fallback)
}

struct OpenedBackend {
    encoder: Box<dyn RecorderEncoderBackend>,
    backend_name: String,
    zero_copy: bool,
    fallback_notice: Option<String>,
}

fn open_backend_with_fallback(
    config: &RecorderStartConfig,
    cli_gpu: &RecorderGpuInfo,
    encoder: &str,
    ring_format: RecordingRingFormat,
    force_mock: bool,
    initial_fallback: Option<String>,
) -> Result<OpenedBackend, String> {
    let render_node = config
        .gpu
        .render_node_path
        .clone()
        .or_else(|| cli_gpu.render_node_path.clone());
    let has_audio = config.audio != CaptureAudioMode::None;
    let is_hdr10 = config.is_hdr10 && ring_format.is_hdr10();
    let open_cfg = EncoderOpenConfig {
        output_path: config.output_path.clone(),
        encoder_name: encoder.to_owned(),
        render_node_path: render_node.clone(),
        width: config.width,
        height: config.height,
        fps: config.fps.clamp(1, 240),
        is_hdr10,
        has_audio,
        input_format: ring_format,
        hdr_metadata: config.hdr_metadata,
    };
    match libav::open_encoder(&open_cfg, force_mock) {
        Ok(backend) => {
            let backend_name = if force_mock {
                "mock".to_owned()
            } else {
                encoder_backend_name(encoder).to_owned()
            };
            let zero_copy = !force_mock && is_hardware_encoder(encoder) && !ring_format.is_memfd();
            Ok(OpenedBackend {
                encoder: backend,
                backend_name,
                zero_copy,
                fallback_notice: initial_fallback,
            })
        }
        Err(hw_err) if is_hardware_encoder(encoder) && ring_format.is_memfd() => {
            let sw = software_fallback_encoder(is_hdr10).to_owned();
            warn!(failed_encoder = encoder, error = %hw_err, fallback = %sw, "falling back to software encoder");
            let sw_cfg = EncoderOpenConfig {
                encoder_name: sw.clone(),
                ..open_cfg
            };
            let backend = libav::open_encoder(&sw_cfg, force_mock)?;
            Ok(OpenedBackend {
                encoder: backend,
                backend_name: encoder_backend_name(&sw).to_owned(),
                zero_copy: false,
                fallback_notice: Some(format!("{encoder} failed ({hw_err}); fell back to {sw}")),
            })
        }
        Err(err) => Err(err),
    }
}

fn encode_slot_frame(
    encoder: &mut dyn RecorderEncoderBackend,
    slot: &RingSlot,
    pts_us: i64,
) -> Result<(), String> {
    match slot {
        RingSlot::MemFd {
            file,
            mapping,
            layout,
        } => {
            let fd = libav::file_fd(file);
            libav::dmabuf_sync_read(fd, true);
            let bytes = mapping.as_slice();
            let mut planes = Vec::with_capacity(layout.planes.len());
            for plane in &layout.planes {
                let start = plane.offset as usize;
                let end = start
                    .checked_add(plane.size as usize)
                    .ok_or_else(|| "plane offset+size overflow".to_owned())?;
                if end > bytes.len() {
                    libav::dmabuf_sync_read(fd, false);
                    return Err(format!(
                        "plane range {start}..{end} exceeds mapped slot size {}",
                        bytes.len()
                    ));
                }
                planes.push(MemPlane {
                    data: &bytes[start..end],
                    stride: plane.stride,
                    offset: plane.offset,
                });
            }
            let res = encoder.push_mem_frame(&planes, pts_us);
            libav::dmabuf_sync_read(fd, false);
            res
        }
        RingSlot::DmaBuf {
            fd,
            layout,
            drm_fourcc,
            total_size,
        } => {
            let mut fds = [-1; 4];
            let mut offsets = [0u32; 4];
            let mut strides = [0u32; 4];
            let raw_fd = fd.as_raw_fd();
            for (idx, plane) in layout.planes.iter().enumerate().take(4) {
                fds[idx] = raw_fd;
                offsets[idx] = plane.offset;
                strides[idx] = plane.stride;
            }
            let frame = DmaBufFrame {
                fds,
                offsets,
                strides,
                num_planes: u32::try_from(layout.planes.len()).unwrap_or(0),
                drm_fourcc: *drm_fourcc,
                modifier: layout.modifier,
                total_size: *total_size,
            };
            encoder.push_dmabuf_frame(&frame, pts_us)
        }
    }
}

fn sync_fd_ready(fd: BorrowedFd<'_>, timeout_ms: u64) -> Result<bool, String> {
    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
    let ts = Timespec {
        tv_sec: (timeout_ms / 1000) as i64,
        tv_nsec: ((timeout_ms % 1000) * 1_000_000) as i64,
    };
    match poll(&mut fds, Some(&ts)) {
        Ok(0) => Ok(false),
        Ok(_) => Ok(true),
        Err(Errno::INTR) => Ok(false),
        Err(err) => Err(format!("poll(acquire_sync_fd) failed: {err}")),
    }
}

fn poll_ipc_readable(stream: &UnixStream, timeout_ms: u64) -> Result<bool, String> {
    let mut fds = [PollFd::new(stream, PollFlags::IN)];
    let ts = Timespec {
        tv_sec: (timeout_ms / 1000) as i64,
        tv_nsec: ((timeout_ms % 1000) * 1_000_000) as i64,
    };
    match poll(&mut fds, Some(&ts)) {
        Ok(0) => Ok(false),
        Ok(_) => {
            let revents = fds[0].revents();
            Ok(revents.contains(PollFlags::IN)
                || revents.contains(PollFlags::HUP)
                || revents.contains(PollFlags::ERR))
        }
        Err(Errno::INTR) => Ok(false),
        Err(err) => Err(format!("poll(ipc_fd) failed: {err}")),
    }
}

fn install_signal_flags() -> Arc<AtomicBool> {
    let stop = Arc::new(AtomicBool::new(false));
    let _ = signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&stop));
    let _ = signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&stop));
    stop
}

struct ActiveSession {
    stream: UnixStream,
    config: RecorderStartConfig,
    slots: Vec<RingSlot>,
    encoder: Box<dyn RecorderEncoderBackend>,
    audio: AudioCaptureHandle,
    clock: VfrClock,
    heartbeat: HeartbeatTracker,
    pending: VecDeque<PendingFrame>,
    frames_written: u64,
    started_at: Instant,
    stop_flag: Arc<AtomicBool>,
}

impl ActiveSession {
    fn drain_pending(&mut self, wait_timeout: Option<Duration>) -> Result<(), String> {
        let deadline = wait_timeout.map(|d| Instant::now() + d);
        while let Some(front) = self.pending.front() {
            let ready = match &front.acquire_sync_fd {
                None => true,
                Some(fd) => {
                    let wait_ms = deadline.map_or(0, |dl| {
                        u64::try_from(dl.saturating_duration_since(Instant::now()).as_millis())
                            .unwrap_or(0)
                    });
                    sync_fd_ready(fd.as_fd(), wait_ms)?
                }
            };
            if !ready {
                if wait_timeout.is_some() {
                    // Timed out draining a stuck fence during shutdown; drop remaining pending frame.
                    let _ = self.pending.pop_front();
                    continue;
                }
                break;
            }
            let Some(frame) = self.pending.pop_front() else {
                break;
            };
            let idx = frame.slot_idx as usize;
            let Some(slot) = self.slots.get(idx) else {
                return Err(format!(
                    "frame slot index {} out of range (slots = {})",
                    frame.slot_idx,
                    self.slots.len()
                ));
            };
            let pts_us = self.clock.normalize(frame.pts_ns);
            encode_slot_frame(self.encoder.as_mut(), slot, pts_us)?;
            self.frames_written += 1;
            self.heartbeat.record_activity(Instant::now());
            let _ = send_recorder_msg(
                &self.stream,
                &RecorderEvent::SlotReleased {
                    slot_idx: frame.slot_idx,
                    frames_written: self.frames_written,
                },
                &[],
            );
        }
        Ok(())
    }

    fn pump_audio_and_heartbeat(&mut self) -> Result<(), String> {
        let now = Instant::now();
        let audio_active = self.config.audio != CaptureAudioMode::None;
        if audio_active {
            let encoder = &mut self.encoder;
            self.audio.drain_due(now, |samples, frames, pts_us, comp| {
                encoder.push_audio_f32le(samples, frames, pts_us, comp)
            })?;
        }
        if self
            .heartbeat
            .should_fire(now, audio_active, self.frames_written > 0)
        {
            let elapsed_us =
                i64::try_from(now.saturating_duration_since(self.started_at).as_micros())
                    .unwrap_or(i64::MAX);
            let pts_us = self
                .clock
                .last_pts_us()
                .map_or(elapsed_us, |last| elapsed_us.max(last + 1));
            self.encoder.flush_heartbeat(pts_us)?;
            self.heartbeat.record_activity(now);
            debug!(pts_us, "flushed static-screen fMP4 heartbeat frame");
        }
        Ok(())
    }

    fn run(mut self) -> Result<(), String> {
        let audio_active = self.config.audio != CaptureAudioMode::None;
        let mut final_pts_ns = 0u64;
        let mut run_error: Option<String> = None;

        while !self.stop_flag.load(Ordering::Relaxed) {
            if let Err(err) = self.drain_pending(None) {
                run_error = Some(err);
                break;
            }
            if let Err(err) = self.pump_audio_and_heartbeat() {
                run_error = Some(err);
                break;
            }

            let timeout_ms = if !self.pending.is_empty() {
                2
            } else if audio_active {
                POLL_AUDIO_MS
            } else {
                POLL_IDLE_MS
            };

            let readable = match poll_ipc_readable(&self.stream, timeout_ms) {
                Ok(r) => r,
                Err(err) => {
                    run_error = Some(err);
                    break;
                }
            };
            if !readable {
                continue;
            }

            match recv_recorder_msg::<RecorderCommand>(&self.stream) {
                Ok((
                    RecorderCommand::Frame {
                        slot_idx,
                        pts_ns,
                        seq: _,
                    },
                    mut fds,
                )) => {
                    if self.pending.len() >= self.slots.len().max(1) {
                        let _ = self.drain_pending(Some(DRAIN_FENCE_TIMEOUT));
                    }
                    let acquire_sync_fd = fds.drain(..).next();
                    self.pending.push_back(PendingFrame {
                        slot_idx,
                        pts_ns,
                        acquire_sync_fd,
                    });
                }
                Ok((RecorderCommand::Stop { final_pts_ns: fp }, _)) => {
                    final_pts_ns = fp;
                    break;
                }
                Ok((RecorderCommand::AttachSlots { .. }, _)) => {
                    run_error = Some("unexpected AttachSlots after session started".to_owned());
                    break;
                }
                Ok((RecorderCommand::Start(_), _)) => {
                    run_error = Some("unexpected duplicate Start command".to_owned());
                    break;
                }
                Err(RecorderProtocolError::Eof) => {
                    debug!("recorder IPC closed by peer; finalizing output");
                    break;
                }
                Err(err) => {
                    run_error = Some(err.to_string());
                    break;
                }
            }
        }

        if let Err(err) = self.drain_pending(Some(DRAIN_FENCE_TIMEOUT))
            && run_error.is_none()
        {
            run_error = Some(err);
        }
        if let Err(err) = self.pump_audio_and_heartbeat()
            && run_error.is_none()
        {
            run_error = Some(err);
        }
        self.audio.stop();

        let elapsed_us = i64::try_from(self.started_at.elapsed().as_micros()).unwrap_or(0);
        let final_pts_us = if final_pts_ns > 0 {
            self.clock.final_pts_us(final_pts_ns)
        } else {
            self.clock
                .last_pts_us()
                .map_or(elapsed_us, |last| elapsed_us.max(last))
        };

        if let Err(err) = self.encoder.finish(final_pts_us)
            && run_error.is_none()
        {
            run_error = Some(err);
        }

        let duration_ms = u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(0);
        if let Some(ref msg) = run_error {
            let _ = send_recorder_msg(
                &self.stream,
                &RecorderEvent::Error {
                    message: msg.clone(),
                },
                &[],
            );
        }
        let _ = send_recorder_msg(
            &self.stream,
            &RecorderEvent::Finished {
                frames: self.frames_written,
                duration_ms,
                error: run_error.clone(),
            },
            &[],
        );
        info!(
            frames = self.frames_written,
            duration_ms,
            encoder = self.encoder.encoder_name(),
            "kylver-recorder session finished"
        );
        Ok(())
    }
}

pub fn run_session(
    stream: UnixStream,
    cli_gpu: RecorderGpuInfo,
    force_mock: bool,
) -> Result<(), String> {
    let stop_flag = install_signal_flags();
    let (cmd, fds) =
        recv_recorder_msg::<RecorderCommand>(&stream).map_err(|err| err.to_string())?;
    let RecorderCommand::Start(config) = cmd else {
        let msg = "first recorder IPC message must be Start".to_owned();
        let _ = send_recorder_msg(
            &stream,
            &RecorderEvent::Error {
                message: msg.clone(),
            },
            &[],
        );
        return Err(msg);
    };

    let (chosen_enc, chosen_backend, chosen_zc, resolved_ring, fallback_notice) =
        choose_initial_encoder(&config, &cli_gpu, force_mock);

    let use_mem_path = force_mock || resolved_ring.is_memfd() || !is_hardware_encoder(&chosen_enc);
    let (ring_format, slots) = if config.ring_format == RecordingRingFormat::Auto
        && config.slots.is_empty()
        && fds.is_empty()
    {
        send_recorder_msg(
            &stream,
            &RecorderEvent::Ready {
                encoder: chosen_enc.clone(),
                backend: chosen_backend.clone(),
                zero_copy: chosen_zc,
                ring_format: resolved_ring,
                fallback_notice: fallback_notice.clone(),
            },
            &[],
        )
        .map_err(|err| err.to_string())?;
        let (next_cmd, slot_fds) =
            recv_recorder_msg::<RecorderCommand>(&stream).map_err(|err| err.to_string())?;
        match next_cmd {
            RecorderCommand::AttachSlots {
                ring_format: rf,
                slots: layouts,
            } => {
                let slot_mem = force_mock || rf.is_memfd() || !is_hardware_encoder(&chosen_enc);
                (rf, attach_slots(rf, layouts, slot_fds, slot_mem)?)
            }
            RecorderCommand::Stop { .. } => {
                let _ = send_recorder_msg(
                    &stream,
                    &RecorderEvent::Finished {
                        frames: 0,
                        duration_ms: 0,
                        error: None,
                    },
                    &[],
                );
                return Ok(());
            }
            _ => {
                let msg = "expected AttachSlots after deferred Auto Ready".to_owned();
                let _ = send_recorder_msg(
                    &stream,
                    &RecorderEvent::Error {
                        message: msg.clone(),
                    },
                    &[],
                );
                return Err(msg);
            }
        }
    } else {
        match attach_slots(resolved_ring, config.slots.clone(), fds, use_mem_path) {
            Ok(slots) => (resolved_ring, slots),
            Err(err) => {
                let _ = send_recorder_msg(
                    &stream,
                    &RecorderEvent::Error {
                        message: err.clone(),
                    },
                    &[],
                );
                return Err(err);
            }
        }
    };

    let opened = match open_backend_with_fallback(
        &config,
        &cli_gpu,
        &chosen_enc,
        ring_format,
        force_mock,
        fallback_notice,
    ) {
        Ok(opened) => opened,
        Err(err) => {
            let _ = send_recorder_msg(
                &stream,
                &RecorderEvent::Error {
                    message: err.clone(),
                },
                &[],
            );
            return Err(err);
        }
    };

    if !(config.ring_format == RecordingRingFormat::Auto && config.slots.is_empty()) {
        send_recorder_msg(
            &stream,
            &RecorderEvent::Ready {
                encoder: opened.encoder.encoder_name().to_owned(),
                backend: opened.backend_name,
                zero_copy: opened.zero_copy,
                ring_format,
                fallback_notice: opened.fallback_notice,
            },
            &[],
        )
        .map_err(|err| err.to_string())?;
    }

    let started_at = Instant::now();
    let audio = AudioCaptureHandle::start(config.audio, started_at);
    ActiveSession {
        stream,
        config,
        slots,
        encoder: opened.encoder,
        audio,
        clock: VfrClock::new(),
        heartbeat: HeartbeatTracker::new(HEARTBEAT_INTERVAL, started_at),
        pending: VecDeque::new(),
        frames_written: 0,
        started_at,
        stop_flag,
    }
    .run()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_protocol::recorder::{Hdr10Metadata, PlaneLayout};
    use std::os::unix::fs::FileExt;

    #[test]
    fn vfr_clock_normalizes_and_clamps_non_monotonic_deltas() {
        let mut clock = VfrClock::new();
        assert_eq!(clock.normalize(100_000_000), 0);
        assert_eq!(clock.normalize(116_667_000), 16_667);
        assert_eq!(clock.normalize(116_667_000), 16_668);
        assert_eq!(clock.normalize(110_000_000), 16_669);
        assert_eq!(clock.normalize(150_000_000), 50_000);
        assert_eq!(clock.final_pts_us(180_000_000), 80_000);
        assert_eq!(clock.final_pts_us(120_000_000), 50_000);
    }

    #[test]
    fn heartbeat_fires_after_2s_only_when_audio_and_frame_exist() {
        let t0 = Instant::now();
        let mut hb = HeartbeatTracker::new(HEARTBEAT_INTERVAL, t0);
        assert!(!hb.should_fire(t0 + Duration::from_secs(3), false, true));
        assert!(!hb.should_fire(t0 + Duration::from_secs(3), true, false));
        assert!(!hb.should_fire(t0 + Duration::from_millis(1999), true, true));
        assert!(hb.should_fire(t0 + Duration::from_secs(2), true, true));
        hb.record_activity(t0 + Duration::from_secs(2));
        assert!(!hb.should_fire(t0 + Duration::from_secs(3), true, true));
        assert!(hb.should_fire(t0 + Duration::from_secs(4), true, true));
    }

    fn create_memfd_file(bytes: &[u8]) -> File {
        let file = tempfile::tempfile().expect("tmp memfd");
        file.set_len(bytes.len() as u64).expect("set_len");
        file.write_all_at(bytes, 0).expect("write");
        file
    }

    #[test]
    fn mock_session_drains_frames_releases_slots_and_finishes_cleanly() {
        let dir = tempfile::tempdir().expect("tempdir");
        let out_path = dir.path().join("mock.mp4");
        let (client, server) = UnixStream::pair().expect("pair");
        let handle =
            std::thread::spawn(move || run_session(server, RecorderGpuInfo::default(), true));

        let w = 16u32;
        let h = 16u32;
        let stride = w * 4;
        let size = stride * h;
        let frame_bytes = vec![128u8; size as usize];
        let s0 = create_memfd_file(&frame_bytes);
        let s1 = create_memfd_file(&frame_bytes);
        let layout = SlotLayout {
            planes: vec![PlaneLayout {
                offset: 0,
                stride,
                size,
            }],
            modifier: 0,
        };
        let cfg = RecorderStartConfig {
            output_path: out_path.to_string_lossy().into_owned(),
            width: w,
            height: h,
            fps: 60,
            audio: CaptureAudioMode::None,
            is_hdr10: false,
            hdr_metadata: None,
            ring_format: RecordingRingFormat::MemFdAbgr8888,
            slots: vec![layout.clone(), layout],
            gpu: RecorderGpuInfo {
                is_software: true,
                ..Default::default()
            },
            preferred_encoder: Some("libx264".to_owned()),
        };
        send_recorder_msg(
            &client,
            &RecorderCommand::Start(cfg),
            &[s0.as_fd(), s1.as_fd()],
        )
        .expect("send start");

        let (ready, _): (RecorderEvent, _) = recv_recorder_msg(&client).expect("ready");
        assert!(matches!(ready, RecorderEvent::Ready { .. }));

        for seq in 0..3u64 {
            send_recorder_msg(
                &client,
                &RecorderCommand::Frame {
                    slot_idx: (seq % 2) as u32,
                    pts_ns: seq * 16_666_667,
                    seq,
                },
                &[],
            )
            .expect("send frame");
            let (ack, _): (RecorderEvent, _) = recv_recorder_msg(&client).expect("slot ack");
            assert!(matches!(
                ack,
                RecorderEvent::SlotReleased {
                    frames_written,
                    ..
                } if frames_written == seq + 1
            ));
        }

        send_recorder_msg(
            &client,
            &RecorderCommand::Stop {
                final_pts_ns: 60_000_000,
            },
            &[],
        )
        .expect("send stop");
        let (done, _): (RecorderEvent, _) = recv_recorder_msg(&client).expect("finished");
        assert!(matches!(
            done,
            RecorderEvent::Finished {
                frames: 3,
                error: None,
                ..
            }
        ));
        handle.join().expect("join").expect("session ok");

        let marker = std::fs::read_to_string(&out_path).expect("read mock marker");
        assert!(marker.contains("frames=3"));
    }

    #[cfg(has_libav)]
    mod libav_e2e {
        use super::*;
        use std::process::Command;

        fn synthetic_nv12(w: u32, h: u32, luma: u8) -> (Vec<u8>, SlotLayout) {
            let y_size = w * h;
            let uv_size = w * (h / 2);
            let mut buf = vec![luma; (y_size + uv_size) as usize];
            buf[y_size as usize..].fill(128);
            let layout = SlotLayout {
                planes: vec![
                    PlaneLayout {
                        offset: 0,
                        stride: w,
                        size: y_size,
                    },
                    PlaneLayout {
                        offset: y_size,
                        stride: w,
                        size: uv_size,
                    },
                ],
                modifier: 0,
            };
            (buf, layout)
        }

        fn synthetic_p010(w: u32, h: u32, luma10: u16) -> (Vec<u8>, SlotLayout) {
            let y_stride = w * 2;
            let y_size = y_stride * h;
            let uv_size = y_stride * (h / 2);
            let mut buf = Vec::with_capacity((y_size + uv_size) as usize);
            let y_val = (luma10 << 6).to_le_bytes();
            let uv_val = (512u16 << 6).to_le_bytes();
            for _ in 0..(w * h) {
                buf.extend_from_slice(&y_val);
            }
            for _ in 0..(w * (h / 2)) {
                buf.extend_from_slice(&uv_val);
            }
            let layout = SlotLayout {
                planes: vec![
                    PlaneLayout {
                        offset: 0,
                        stride: y_stride,
                        size: y_size,
                    },
                    PlaneLayout {
                        offset: y_size,
                        stride: y_stride,
                        size: uv_size,
                    },
                ],
                modifier: 0,
            };
            (buf, layout)
        }

        fn synthetic_abgr8888(w: u32, h: u32, r: u8) -> (Vec<u8>, SlotLayout) {
            let stride = w * 4;
            let size = stride * h;
            let mut buf = Vec::with_capacity(size as usize);
            for _ in 0..(w * h) {
                buf.extend_from_slice(&[r, 80, 160, 255]);
            }
            let layout = SlotLayout {
                planes: vec![PlaneLayout {
                    offset: 0,
                    stride,
                    size,
                }],
                modifier: 0,
            };
            (buf, layout)
        }

        fn synthetic_xbgr2101010(w: u32, h: u32, r10: u32) -> (Vec<u8>, SlotLayout) {
            let stride = w * 4;
            let size = stride * h;
            let px: u32 = (r10 & 0x3ff) | ((400u32 & 0x3ff) << 10) | ((700u32 & 0x3ff) << 20);
            let mut buf = Vec::with_capacity(size as usize);
            for _ in 0..(w * h) {
                buf.extend_from_slice(&px.to_le_bytes());
            }
            let layout = SlotLayout {
                planes: vec![PlaneLayout {
                    offset: 0,
                    stride,
                    size,
                }],
                modifier: 0,
            };
            (buf, layout)
        }

        fn ffprobe_json(path: &std::path::Path, extra_args: &[&str]) -> serde_json::Value {
            let out = Command::new("ffprobe")
                .args(["-v", "error", "-print_format", "json"])
                .args(extra_args)
                .arg(path)
                .output()
                .expect("run ffprobe");
            assert!(
                out.status.success(),
                "ffprobe failed on {}: {}",
                path.display(),
                String::from_utf8_lossy(&out.stderr)
            );
            serde_json::from_slice(&out.stdout).expect("parse ffprobe json")
        }

        fn record_synthetic_clip(
            path: &std::path::Path,
            ring_format: RecordingRingFormat,
            is_hdr10: bool,
            audio: CaptureAudioMode,
            pts_list: &[u64],
            payloads: &[Vec<u8>],
            layout: SlotLayout,
        ) {
            let (client, server) = UnixStream::pair().expect("pair");
            let handle =
                std::thread::spawn(move || run_session(server, RecorderGpuInfo::default(), false));

            let files: Vec<File> = payloads.iter().map(|b| create_memfd_file(b)).collect();
            let fd_refs: Vec<BorrowedFd<'_>> = files.iter().map(AsFd::as_fd).collect();
            let cfg = RecorderStartConfig {
                output_path: path.to_string_lossy().into_owned(),
                width: 64,
                height: 64,
                fps: 60,
                audio,
                is_hdr10,
                hdr_metadata: is_hdr10.then(Hdr10Metadata::default),
                ring_format,
                slots: vec![layout; files.len()],
                gpu: RecorderGpuInfo {
                    is_software: true,
                    ..Default::default()
                },
                preferred_encoder: Some(if is_hdr10 { "libx265" } else { "libx264" }.to_owned()),
            };
            send_recorder_msg(&client, &RecorderCommand::Start(cfg), &fd_refs).expect("send start");
            let (ready, _): (RecorderEvent, _) = recv_recorder_msg(&client).expect("ready");
            assert!(
                matches!(ready, RecorderEvent::Ready { .. }),
                "got {ready:?}"
            );

            for (seq, &pts_ns) in pts_list.iter().enumerate() {
                send_recorder_msg(
                    &client,
                    &RecorderCommand::Frame {
                        slot_idx: (seq % files.len()) as u32,
                        pts_ns,
                        seq: seq as u64,
                    },
                    &[],
                )
                .expect("send frame");
                let (ack, _): (RecorderEvent, _) = recv_recorder_msg(&client).expect("ack");
                assert!(matches!(ack, RecorderEvent::SlotReleased { .. }));
            }

            let final_pts = pts_list.last().copied().unwrap_or(0) + 50_000_000;
            send_recorder_msg(
                &client,
                &RecorderCommand::Stop {
                    final_pts_ns: final_pts,
                },
                &[],
            )
            .expect("stop");
            let (done, _): (RecorderEvent, _) = recv_recorder_msg(&client).expect("done");
            assert!(
                matches!(done, RecorderEvent::Finished { error: None, .. }),
                "unexpected finished: {done:?}"
            );
            handle.join().expect("join").expect("session ok");
        }

        #[test]
        fn real_libav_sdr_nv12_and_abgr8888_vfr_bt709() {
            let dir = tempfile::tempdir().expect("tempdir");
            let vfr_pts = [0, 33_000_000, 120_000_000, 250_000_000];

            let (nv0, nv_layout) = synthetic_nv12(64, 64, 40);
            let (nv1, _) = synthetic_nv12(64, 64, 200);
            let nv_path = dir.path().join("sdr_nv12.mp4");
            record_synthetic_clip(
                &nv_path,
                RecordingRingFormat::Nv12,
                false,
                CaptureAudioMode::None,
                &vfr_pts,
                &[nv0, nv1],
                nv_layout,
            );

            let (rg0, rg_layout) = synthetic_abgr8888(64, 64, 40);
            let (rg1, _) = synthetic_abgr8888(64, 64, 220);
            let rg_path = dir.path().join("sdr_abgr.mp4");
            record_synthetic_clip(
                &rg_path,
                RecordingRingFormat::MemFdAbgr8888,
                false,
                CaptureAudioMode::None,
                &vfr_pts,
                &[rg0, rg1],
                rg_layout,
            );

            for path in [&nv_path, &rg_path] {
                let info = ffprobe_json(path, &["-show_streams", "-show_frames"]);
                let stream = info["streams"]
                    .as_array()
                    .and_then(|arr| arr.iter().find(|s| s["codec_type"] == "video"))
                    .expect("video stream");
                assert_eq!(stream["color_primaries"], "bt709", "{}", path.display());
                assert_eq!(stream["color_space"], "bt709", "{}", path.display());
                assert_eq!(
                    stream["color_transfer"],
                    "iec61966-2-1",
                    "{}",
                    path.display()
                );

                let pts: Vec<f64> = info["frames"]
                    .as_array()
                    .expect("frames")
                    .iter()
                    .filter_map(|f| f["pts_time"].as_str()?.parse::<f64>().ok())
                    .collect();
                assert!(
                    pts.len() >= 4,
                    "expected >=4 frames in {}, got {pts:?}",
                    path.display()
                );
                assert!(
                    pts.windows(2).all(|w| w[1] > w[0]),
                    "non-monotonic pts: {pts:?}"
                );
                let max_gap = pts.windows(2).map(|w| w[1] - w[0]).fold(0.0_f64, f64::max);
                assert!(max_gap >= 0.08, "expected VFR gap >= 0.08s, got {pts:?}");
            }
        }

        #[test]
        fn real_libav_hdr10_p010_and_xbgr2101010_emit_mdcv_and_clli() {
            let dir = tempfile::tempdir().expect("tempdir");
            let vfr_pts = [0, 33_000_000, 100_000_000];

            let (p0, p0_layout) = synthetic_p010(64, 64, 250);
            let (p1, _) = synthetic_p010(64, 64, 700);
            let p0_path = dir.path().join("hdr_p010.mp4");
            record_synthetic_clip(
                &p0_path,
                RecordingRingFormat::P010,
                true,
                CaptureAudioMode::None,
                &vfr_pts,
                &[p0, p1],
                p0_layout,
            );

            let (x0, x_layout) = synthetic_xbgr2101010(64, 64, 200);
            let (x1, _) = synthetic_xbgr2101010(64, 64, 900);
            let x_path = dir.path().join("hdr_xbgr.mp4");
            record_synthetic_clip(
                &x_path,
                RecordingRingFormat::MemFdXbgr2101010,
                true,
                CaptureAudioMode::None,
                &vfr_pts,
                &[x0, x1],
                x_layout,
            );

            for path in [&p0_path, &x_path] {
                let info = ffprobe_json(path, &["-show_streams", "-show_frames"]);
                let stream = info["streams"]
                    .as_array()
                    .and_then(|arr| arr.iter().find(|s| s["codec_type"] == "video"))
                    .expect("video stream");
                assert_eq!(stream["color_primaries"], "bt2020", "{}", path.display());
                assert_eq!(stream["color_transfer"], "smpte2084", "{}", path.display());
                assert_eq!(stream["color_space"], "bt2020nc", "{}", path.display());
                assert_eq!(stream["codec_tag_string"], "hvc1", "{}", path.display());

                let text = info.to_string();
                assert!(
                    text.contains("Mastering display metadata"),
                    "missing Mastering display metadata in {}: {text}",
                    path.display()
                );
                assert!(
                    text.contains("Content light level metadata"),
                    "missing Content light level metadata in {}: {text}",
                    path.display()
                );
            }
        }

        #[test]
        fn real_libav_silent_video_with_continuous_audio_and_sigkill_playable() {
            let dir = tempfile::tempdir().expect("tempdir");
            let out_path = dir.path().join("static_audio.mp4");
            let (client, server) = UnixStream::pair().expect("pair");
            let handle =
                std::thread::spawn(move || run_session(server, RecorderGpuInfo::default(), false));

            let (rg0, layout) = synthetic_abgr8888(64, 64, 90);
            let f0 = create_memfd_file(&rg0);
            let cfg = RecorderStartConfig {
                output_path: out_path.to_string_lossy().into_owned(),
                width: 64,
                height: 64,
                fps: 30,
                audio: CaptureAudioMode::Both,
                is_hdr10: false,
                hdr_metadata: None,
                ring_format: RecordingRingFormat::MemFdAbgr8888,
                slots: vec![layout],
                gpu: RecorderGpuInfo {
                    is_software: true,
                    ..Default::default()
                },
                preferred_encoder: Some("libx264".to_owned()),
            };
            send_recorder_msg(&client, &RecorderCommand::Start(cfg), &[f0.as_fd()]).expect("start");
            let (ready, _): (RecorderEvent, _) = recv_recorder_msg(&client).expect("ready");
            assert!(matches!(ready, RecorderEvent::Ready { .. }));

            // Send one video frame then hold static for >2.2s so heartbeat + continuous audio run.
            send_recorder_msg(
                &client,
                &RecorderCommand::Frame {
                    slot_idx: 0,
                    pts_ns: 0,
                    seq: 0,
                },
                &[],
            )
            .expect("frame 0");
            let _ = recv_recorder_msg::<RecorderEvent>(&client).expect("ack 0");
            std::thread::sleep(Duration::from_millis(2350));

            send_recorder_msg(
                &client,
                &RecorderCommand::Stop {
                    final_pts_ns: 2_350_000_000,
                },
                &[],
            )
            .expect("stop");
            let (done, _): (RecorderEvent, _) = recv_recorder_msg(&client).expect("done");
            assert!(matches!(done, RecorderEvent::Finished { error: None, .. }));
            handle.join().expect("join").expect("ok");

            let info = ffprobe_json(&out_path, &["-show_streams", "-show_format"]);
            let streams = info["streams"].as_array().expect("streams");
            assert!(streams.iter().any(|s| s["codec_type"] == "video"));
            assert!(streams.iter().any(|s| s["codec_type"] == "audio"));
            let duration: f64 = info["format"]["duration"]
                .as_str()
                .expect("duration")
                .parse()
                .expect("parse duration");
            assert!(duration >= 2.0, "expected >= 2.0s duration, got {duration}");

            // Simulate SIGKILL by writing a real fMP4 with no trailer (dropping handle mid-stream).
            let crash_path = dir.path().join("crash_fmp4.mp4");
            let mut enc = libav::open_encoder(
                &EncoderOpenConfig {
                    output_path: crash_path.to_string_lossy().into_owned(),
                    encoder_name: "libx264".to_owned(),
                    render_node_path: None,
                    width: 64,
                    height: 64,
                    fps: 30,
                    is_hdr10: false,
                    has_audio: true,
                    input_format: RecordingRingFormat::MemFdAbgr8888,
                    hdr_metadata: None,
                },
                false,
            )
            .expect("open encoder");
            let stride = 64 * 4;
            enc.push_mem_frame(
                &[MemPlane {
                    data: &rg0,
                    stride,
                    offset: 0,
                }],
                0,
            )
            .expect("frame 0");
            enc.push_audio_f32le(&vec![0.0f32; 2048], 1024, 0, 0)
                .expect("audio 0");
            enc.flush_heartbeat(2_000_000).expect("heartbeat");
            // Drop without calling finish() -> no moov trailer written, matching SIGKILL.
            drop(enc);

            let crash_info = ffprobe_json(&crash_path, &["-show_streams"]);
            assert!(
                crash_info["streams"]
                    .as_array()
                    .is_some_and(|s| s.iter().any(|st| st["codec_type"] == "video")),
                "fragmented MP4 without trailer must remain playable"
            );
        }
    }
}
