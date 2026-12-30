// SPDX-License-Identifier: MIT

use std::{
    alloc::{GlobalAlloc, Layout, System},
    os::unix::net::UnixStream,
    path::PathBuf,
    process::{Command, Stdio},
    sync::atomic::{AtomicI64, AtomicUsize, Ordering},
    time::{Duration, Instant},
};

use kylver_core::{OutputId, Size};
use kylver_gpu::{CapturePixelFormat, MappedCaptureFrame};
use kylver_protocol::{
    ipc::{CaptureAudioMode, CaptureEventPayload, CaptureTarget},
    recorder::{
        RecorderCommand, RecorderEvent, RecorderProbeResult, RecordingRingFormat,
        recv_recorder_msg, send_recorder_msg,
    },
};
use smithay::reexports::{calloop::EventLoop, wayland_server::Display};

use super::super::{
    ActiveRecording, CaptureManager,
    recording::client::{
        MemFdRingSlot, ProbeState, RecorderClient, RecorderHandshake, RecordingGpuContext,
        RecordingRingBackend, RecordingRingState, copy_mapped_frame_to_slice, is_hardware_encoder,
        is_vaapi_encoder, select_encoder_plan, software_fallback_for_encoder,
    },
};
use crate::{
    backend::drm::{DeferredGpuPin, DeferredGpuPinReleaser},
    state::KylverState,
};

struct CountingAlloc;

static TRACK_TID: AtomicI64 = AtomicI64::new(0);
static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);

#[expect(
    unsafe_code,
    reason = "scoping GlobalAlloc counting to the current test thread requires SYS_gettid"
)]
fn current_tid() -> i64 {
    // SAFETY: `SYS_gettid` is async-signal-safe, takes no pointers, and cannot allocate.
    unsafe { libc::syscall(libc::SYS_gettid) as i64 }
}

#[expect(
    unsafe_code,
    reason = "measuring zero heap allocations during MemFd direct copy requires a GlobalAlloc wrapper in unit tests"
)]
// SAFETY: Delegates directly to `System` while optionally counting allocations on the tracked test thread.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let tracked = TRACK_TID.load(Ordering::Relaxed);
        if tracked != 0 && current_tid() == tracked {
            ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: Caller satisfies `GlobalAlloc::alloc` preconditions for forwarding to `System`.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: Caller satisfies `GlobalAlloc::dealloc` preconditions for forwarding to `System`.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL_ALLOC: CountingAlloc = CountingAlloc;

fn gpu_ctx(
    render_node_path: Option<&str>,
    is_nvidia: bool,
    is_software: bool,
) -> RecordingGpuContext {
    RecordingGpuContext {
        render_node_path: render_node_path.map(PathBuf::from),
        is_nvidia,
        is_software,
        allow_nvenc: false,
    }
}

fn hw_probe() -> RecorderProbeResult {
    RecorderProbeResult {
        sdr_encoder: "h264_vaapi".to_owned(),
        sdr_backend: "vaapi".to_owned(),
        sdr_zero_copy: true,
        sdr_ring_format: RecordingRingFormat::Nv12,
        hdr10_encoder: Some("hevc_vaapi".to_owned()),
        hdr10_backend: Some("vaapi".to_owned()),
        hdr10_zero_copy: true,
        hdr10_ring_format: Some(RecordingRingFormat::P010),
        vulkan_video_supported: false,
        vaapi_supported: true,
        libav_available: true,
        fallback_notice: None,
    }
}

fn test_active_recording(
    output_id: OutputId,
    (width, height): (u32, u32),
    is_hdr10: bool,
    encoder: &str,
    ring: RecordingRingState,
    client: Option<RecorderClient>,
) -> ActiveRecording {
    let now = Instant::now();
    let awaiting_ready = matches!(ring.backend, RecordingRingBackend::PendingAuto);
    ActiveRecording {
        session_id: 42,
        target_output_id: output_id,
        target: CaptureTarget::FullScreen,
        only_window: None,
        region: [0, 0, width as i32, height as i32],
        width,
        height,
        audio: CaptureAudioMode::None,
        fps: 60,
        include_cursor: false,
        is_hdr10,
        display_peak_nits: 1000.0,
        display_min_nits: 0.005,
        max_fall_nits: 400.0,
        output_path: PathBuf::from("/tmp/rec-test.mp4"),
        encoder: encoder.to_owned(),
        started_at: now,
        started_at_unix_ms: 0,
        next_frame_at: now,
        frame_interval: Duration::from_millis(16),
        frames_written: 0,
        awaiting_ready,
        pending_attach_format: None,
        ring,
        client,
    }
}

#[test]
fn probe_state_plan_selection_and_hw_failure_cache_invalidation() {
    assert!(is_vaapi_encoder("h264_vaapi"));
    assert!(is_hardware_encoder("hevc_vulkan"));
    assert!(!is_hardware_encoder("libx264"));
    assert_eq!(software_fallback_for_encoder(false), "libx264");
    assert_eq!(software_fallback_for_encoder(true), "libx265");

    let pending = select_encoder_plan(&ProbeState::Pending, false, false, false);
    assert!(pending.awaiting_probe);
    assert_eq!(pending.encoder, "auto");
    assert_eq!(pending.ring_format, RecordingRingFormat::Auto);

    let failed = select_encoder_plan(
        &ProbeState::Failed("missing".to_owned()),
        true,
        false,
        false,
    );
    assert!(!failed.awaiting_probe);
    assert_eq!(failed.encoder, "libx265");
    assert_eq!(failed.ring_format, RecordingRingFormat::MemFdXbgr2101010);

    let mut mgr = CaptureManager::new();
    mgr.set_recording_gpu_context(gpu_ctx(Some("/dev/dri/renderD129"), false, false));
    mgr.set_probe_state_for_test(ProbeState::Ready(hw_probe()));
    mgr.invalidate_failed_hw_encoder_cache("h264_vaapi", false);
    mgr.invalidate_failed_hw_encoder_cache("hevc_vaapi", true);
    let sdr = select_encoder_plan(
        &mgr.probe_state,
        false,
        mgr.hw_sdr_failed,
        mgr.hw_hdr10_failed,
    );
    let hdr = select_encoder_plan(
        &mgr.probe_state,
        true,
        mgr.hw_sdr_failed,
        mgr.hw_hdr10_failed,
    );
    assert_eq!(sdr.encoder, "libx264");
    assert_eq!(sdr.ring_format, RecordingRingFormat::MemFdAbgr8888);
    assert_eq!(hdr.encoder, "libx265");
    assert_eq!(hdr.ring_format, RecordingRingFormat::MemFdXbgr2101010);

    mgr.set_recording_gpu_context(gpu_ctx(Some("/dev/dri/renderD130"), false, false));
    assert!(!mgr.hw_sdr_failed);
    assert!(!mgr.hw_hdr10_failed);
    assert_eq!(mgr.probe_state, ProbeState::Pending);
}

#[test]
fn pending_probe_defers_auto_ring_allocation_until_ready_and_sends_attach_slots() {
    let (parent, child) = UnixStream::pair().expect("pair");
    let client = RecorderClient::from_stream_and_child_for_test(
        parent,
        None,
        RecorderHandshake::AwaitingReadyForAuto {
            preferred_encoder: None,
        },
    );
    let mut mgr = CaptureManager::new();
    mgr.active_recording = Some(test_active_recording(
        OutputId(1),
        (16, 16),
        false,
        "auto",
        RecordingRingState::pending_auto(),
        Some(client),
    ));

    // Before Ready arrives, idle recording must not wake the compositor event loop.
    assert!(mgr.next_recording_wait().is_none());
    assert!(!mgr.recording_frame_due());

    send_recorder_msg(
        &child,
        &RecorderEvent::Ready {
            encoder: "libx264".to_owned(),
            backend: "software".to_owned(),
            zero_copy: false,
            ring_format: RecordingRingFormat::MemFdAbgr8888,
            fallback_notice: None,
        },
        &[],
    )
    .expect("send Ready");

    let (keep, events, snap) = mgr.poll_recorder_ipc(Some(42), None, None);
    assert!(keep);
    assert!(events.is_empty());
    assert!(snap);

    let (cmd, fds): (RecorderCommand, Vec<_>) =
        recv_recorder_msg(&child).expect("recv AttachSlots");
    match cmd {
        RecorderCommand::AttachSlots { ring_format, slots } => {
            assert_eq!(ring_format, RecordingRingFormat::MemFdAbgr8888);
            assert_eq!(slots.len(), 3);
            assert_eq!(fds.len(), 3);
        }
        other => panic!("expected AttachSlots, got {other:?}"),
    }
    let rec = mgr.active_recording.as_ref().expect("still active");
    assert!(!rec.awaiting_ready);
    assert_eq!(rec.encoder, "libx264");
    assert!(rec.ring.is_memfd());
    assert!(mgr.next_recording_wait().is_some());
}

#[test]
fn recorder_eof_and_enospc_error_clean_up_invalidate_hw_cache_and_reap_nonblocking() {
    for (send_error, expect_msg) in [
        (Some("ENOSPC: no space left on device"), "ENOSPC"),
        (None, "EOF"),
    ] {
        let (parent, child) = UnixStream::pair().expect("pair");
        let sleep_child = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn dummy child");
        let client = RecorderClient::from_stream_and_child_for_test(
            parent,
            Some(sleep_child),
            RecorderHandshake::Streaming,
        );
        let mut mgr = CaptureManager::new();
        mgr.set_probe_state_for_test(ProbeState::Ready(hw_probe()));
        mgr.active_recording = Some(test_active_recording(
            OutputId(1),
            (16, 16),
            false,
            "h264_vaapi",
            RecordingRingState::allocate_memfd(16, 16, false).expect("memfd"),
            Some(client),
        ));

        if let Some(msg) = send_error {
            send_recorder_msg(
                &child,
                &RecorderEvent::Error {
                    message: msg.to_owned(),
                },
                &[],
            )
            .expect("send Error");
        } else {
            drop(child);
        }

        let start = Instant::now();
        let (keep, events, snap) = mgr.poll_recorder_ipc(Some(42), None, None);
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "reap must not block"
        );
        assert!(!keep);
        assert!(snap);
        assert!(mgr.active_recording.is_none());
        assert!(mgr.hw_sdr_failed, "HW failure must invalidate probe cache");
        assert!(
            events
                .iter()
                .any(|e| matches!(e, CaptureEventPayload::RecordingStopped { .. }))
        );
        assert!(events.iter().any(|e| matches!(
            e,
            CaptureEventPayload::Error { message } if message.contains(expect_msg)
        )));
    }
}

#[test]
fn deferred_gpu_pin_handoff_runs_on_stop_lock_and_hdr_toggle() {
    use super::super::recording::client::PendingRingSubmit;
    use std::os::fd::OwnedFd;

    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-rec-pin-test".to_owned(),
        Size::new(64, 64),
        true,
        None,
        None,
        None,
    )
    .expect("state");
    let out_id = state.core.focused_output();
    let mut event_loop = EventLoop::<Vec<u64>>::try_new().expect("event loop");
    let mut releaser = DeferredGpuPinReleaser::new();
    let mut completed_ids = Vec::new();

    for mode in ["stop", "lock", "hdr_toggle"] {
        let (read_fd, write_fd) = UnixStream::pair().expect("pair");
        let mut ring = RecordingRingState::headless();
        ring.in_flight_submits.push(PendingRingSubmit {
            slot_idx: 0,
            release_sync_fd: Some(OwnedFd::from(read_fd)),
            submission: None,
            planar_pin: None,
            packed_pin: None,
            source_pin: None,
        });
        let mut mgr = CaptureManager::new();
        if mode == "hdr_toggle"
            && let Some(out) = state.outputs.get_mut(out_id)
        {
            out.info.hdr_enabled = true;
        }
        mgr.active_recording = Some(test_active_recording(
            out_id,
            (16, 16),
            mode == "hdr_toggle",
            "headless-mock",
            ring,
            None,
        ));
        match mode {
            "stop" => {
                let _ = mgr.stop_recording().expect("stop");
            }
            "lock" => {
                let _ = mgr.abort_all_for_session_lock();
            }
            _ => {
                if let Some(out) = state.outputs.get_mut(out_id) {
                    out.info.hdr_enabled = false;
                }
                assert!(mgr.finalize_hdr10_if_output_turned_sdr_for_test(&mut state));
            }
        }
        let pins = mgr.take_retired_recording_pins();
        assert_eq!(pins.len(), 1, "{mode} must retire in-flight GPU pin");
        for pin in pins {
            assert!(
                releaser.defer_in(
                    &event_loop.handle(),
                    DeferredGpuPin::from_recording_pin(pin),
                    |id, done| {
                        done.push(id);
                    },
                ),
                "unsignaled fence must defer in DeferredGpuPinReleaser"
            );
        }
        assert_eq!(releaser.len(), 1);
        drop(write_fd);
        event_loop
            .dispatch(Some(Duration::from_millis(50)), &mut completed_ids)
            .expect("dispatch");
        assert_eq!(
            completed_ids.len(),
            1,
            "{mode} pin must release on fence signal"
        );
        for id in completed_ids.drain(..) {
            assert!(releaser.complete(id).is_some());
        }
        assert!(releaser.is_empty());
    }
}

#[test]
fn next_recording_wait_is_none_while_idle_without_damage() {
    let mut mgr = CaptureManager::new();
    assert!(mgr.next_recording_wait().is_none());

    let mut ring = RecordingRingState::headless();
    ring.mark_slot_submitted(0);
    assert!(!ring.pending_damage);
    mgr.active_recording = Some(test_active_recording(
        OutputId(1),
        (16, 16),
        false,
        "headless-mock",
        ring,
        None,
    ));
    assert!(mgr.next_recording_wait().is_none());
    assert!(!mgr.recording_frame_due());
    assert!(mgr.recording_deadline().is_none());

    mgr.mark_recording_output_dirty(OutputId(1));
    assert!(mgr.next_recording_wait().is_some());
    assert!(mgr.recording_frame_due());
    assert!(mgr.recording_deadline().is_some());
}

#[test]
fn memfd_direct_copy_performs_zero_heap_allocations() {
    let mut slot = MemFdRingSlot::allocate(16, 16).expect("memfd slot");
    let src = vec![0x42u8; 256 * 16];
    let frame = MappedCaptureFrame {
        generation: 1,
        width: 16,
        height: 16,
        padded_bytes_per_row: 256,
        pixel_format: CapturePixelFormat::Rgba8Opaque,
        data: &src,
    };

    let tid = current_tid();
    ALLOC_COUNT.store(0, Ordering::SeqCst);
    TRACK_TID.store(tid, Ordering::SeqCst);
    let res = slot.copy_from_mapped_frame(&frame, false);
    TRACK_TID.store(0, Ordering::SeqCst);
    res.expect("direct copy");
    assert_eq!(
        ALLOC_COUNT.load(Ordering::SeqCst),
        0,
        "MemFd direct copy must not allocate on the heap"
    );
    assert_eq!(&slot.as_slice()[..4], &[0x42, 0x42, 0x42, u8::MAX]);

    let mut dst = [0u8; 16 * 16 * 4];
    let hdr_frame = MappedCaptureFrame {
        pixel_format: CapturePixelFormat::Rgb10a2Raw,
        ..frame
    };
    copy_mapped_frame_to_slice(&hdr_frame, (16, 16), 64, true, &mut dst).expect("hdr copy");
    assert_eq!(&dst[..4], &[0x42, 0x42, 0x42, 0x42]);
}

#[test]
fn gpu_dmabuf_recording_keeps_capture_readback_buffer_allocation_count_zero() {
    let Ok(ctx) = kylver_gpu::VulkanHostContext::new_headless_fallback() else {
        return;
    };
    if !ctx.supports_dmabuf_export() {
        return;
    }
    let mut panel_host = kylver_gpu::MemfdPanelHost::new_internal_texture(ctx);
    let mut scene =
        crate::backend::scene::StageBSceneHost::new(panel_host.context()).expect("scene");
    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-rec-zero-alloc-test".to_owned(),
        Size::new(64, 64),
        true,
        None,
        None,
        None,
    )
    .expect("state");
    let out_id = state.core.focused_output();
    let ring = RecordingRingState::allocate_best(
        RecordingRingFormat::Xrgb8888,
        (64, 64),
        false,
        false,
        scene.capture_context_ref(),
        Some(panel_host.context()),
    )
    .expect("packed ring");
    assert!(ring.is_dmabuf());
    let (parent, child) = UnixStream::pair().expect("pair");
    let client =
        RecorderClient::from_stream_and_child_for_test(parent, None, RecorderHandshake::Streaming);
    state.capture.active_recording = Some(test_active_recording(
        out_id,
        (64, 64),
        false,
        "h264_vaapi",
        ring,
        Some(client),
    ));
    let mut sync_pool = kylver_gpu::ExplicitSyncPool::new(panel_host.context());
    state.process_wgpu_captures_nonblocking_for_output(
        &mut scene,
        &mut panel_host,
        Some(out_id),
        None,
        false,
        true,
        crate::image_capture::AsyncCaptureContext {
            explicit_sync: Some(&mut sync_pool),
            source_surface: None,
            source_pin: None,
            pinned_slots: None,
            skip_outputs: None,
        },
    );
    let _ = child;
    assert_eq!(scene.capture_readback.buffer_allocation_count(), 0);
}
