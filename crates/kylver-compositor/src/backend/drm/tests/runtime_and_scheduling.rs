// SPDX-License-Identifier: MIT

use super::*;
use kylver_gpu::wgpu;

#[test]
fn drm_wgpu_maintenance_polls_once_per_active_tick_and_on_vblank_to_idle() {
    use kylver_gpu::{ExplicitSyncPool, VulkanHostContext};

    use super::DrmWgpuMaintenance;

    let ctx = VulkanHostContext::new_headless_fallback().expect("headless fallback ctx");
    let mut explicit_sync = ExplicitSyncPool::new(&ctx);
    let mut maint = DrmWgpuMaintenance::new();

    // Turn 1: steady 144 Hz active tick (`VBlank` -> `prepare_drm_render_tick` -> `render` ->
    // post-turn check) MUST run non-blocking `wgpu::Device::poll(PollType::Poll)` EXACTLY
    // ONCE (never double-polling in the same event-loop turn).
    maint.begin_turn();
    maint.mark_dirty(); // DrmEvent::VBlank fired
    let report = maint.run_poll(&ctx, &mut explicit_sync); // prepare_drm_render_tick
    assert!(report.polled_wgpu);
    assert_eq!(maint.poll_count(), 1);
    maint.mark_dirty(); // render_composited_dmabuf_frame_for_slot submitted new frame
    assert!(
        !maint.should_poll_post_turn(explicit_sync.in_flight_batch_count() > 0),
        "post-turn maintenance must NOT double-poll when prepare_drm_render_tick already polled this turn"
    );
    assert!(
        maint.is_dirty(),
        "dirty flag must remain set for the newly submitted frame's upcoming VBlank"
    );

    // Turn 2: final VBlank arrives and desktop goes IDLE (no `prepare_drm_render_tick`).
    // Post-turn maintenance MUST poll ONCE so the final frame's GPU submission and
    // any dropped window/panel GPU textures are reclaimed immediately.
    maint.begin_turn();
    maint.mark_dirty(); // DrmEvent::VBlank fired for final frame
    assert!(maint.should_poll_post_turn(explicit_sync.in_flight_batch_count() > 0));
    let post_report = maint.run_poll(&ctx, &mut explicit_sync);
    assert!(post_report.polled_wgpu);
    assert_eq!(maint.poll_count(), 2);
    assert!(!maint.is_dirty());

    // Turn 3: subsequent completely idle turn with 0 in-flight batches performs 0 extra polls.
    maint.begin_turn();
    assert!(!maint.should_poll_post_turn(explicit_sync.in_flight_batch_count() > 0));
    assert_eq!(maint.poll_count(), 2);

    // Turn 4: idle turn where a background client disconnects and evicts buffers marks dirty
    // and triggers exactly one non-blocking poll to free deferred GPU drops.
    maint.begin_turn();
    maint.mark_dirty();
    assert!(maint.should_poll_post_turn(explicit_sync.in_flight_batch_count() > 0));
    let evict_report = maint.run_poll(&ctx, &mut explicit_sync);
    assert!(evict_report.polled_wgpu);
    assert_eq!(maint.poll_count(), 3);
    assert!(!maint.is_dirty());
}

fn create_maintenance_test_texture(ctx: &kylver_gpu::VulkanHostContext) -> wgpu::Texture {
    ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("kylver-test-drm-maint-dropped-tex"),
        size: wgpu::Extent3d {
            width: 16,
            height: 16,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

fn readiness_tuple(snap: DrmLoopReadiness) -> (bool, bool, bool, bool) {
    (
        snap.should_accept_wayland(),
        snap.should_dispatch_wayland(false),
        snap.should_dispatch_xwayland(false, false),
        snap.should_poll_ipc(false),
    )
}

fn register_readiness_pipe(
    handle: &smithay::reexports::calloop::LoopHandle<'static, DrmLoopReadiness>,
    fd: &std::os::fd::OwnedFd,
    mark: fn(&mut DrmLoopReadiness),
) {
    use std::os::fd::AsFd;

    use smithay::reexports::calloop::{
        Interest, Mode as TriggerMode, PostAction, generic::Generic,
    };

    let cloned = fd.as_fd().try_clone_to_owned().expect("clone pipe fd");
    handle
        .insert_source(
            Generic::new(cloned, Interest::READ, TriggerMode::Level),
            move |_, _, r| {
                mark(r);
                Ok(PostAction::Continue)
            },
        )
        .expect("insert pipe source");
}

#[test]
fn drm_wgpu_maintenance_retires_real_wgpu_work_with_vulkan_fence_or_zero_batches() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use kylver_gpu::{ExplicitSyncPool, VulkanHostContext};

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut explicit_sync = ExplicitSyncPool::with_max_pool_size(&ctx, 4);
    let mut maint = DrmWgpuMaintenance::new();

    if explicit_sync.is_explicit() {
        let rel = explicit_sync
            .prepare_release_sync()
            .expect("prepare release sync");
        let fd = explicit_sync
            .submit_wait_and_signal_batch(&ctx, &[], Some(&rel))
            .expect("submit VulkanFence batch");
        drop(fd);
        assert_eq!(explicit_sync.in_flight_batch_count(), 1);
    }

    let dropped_tex = create_maintenance_test_texture(&ctx);
    let staging = ctx.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some("kylver-test-drm-maint-staging"),
        size: 64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let enc = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-test-drm-maint-enc"),
        });
    let _sub = ctx.queue().submit([enc.finish()]);
    drop(dropped_tex);

    let mapped = Arc::new(AtomicBool::new(false));
    let mapped_cb = Arc::clone(&mapped);
    staging
        .slice(..)
        .map_async(wgpu::MapMode::Read, move |res| {
            if res.is_ok() {
                mapped_cb.store(true, Ordering::Release);
            }
        });

    for _ in 0..200 {
        maint.begin_turn();
        maint.mark_dirty();
        assert!(maint.run_poll(&ctx, &mut explicit_sync).polled_wgpu);
        if mapped.load(Ordering::Acquire) && explicit_sync.in_flight_batch_count() == 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }

    assert!(mapped.load(Ordering::Acquire));
    assert_eq!(explicit_sync.in_flight_batch_count(), 0);
    assert_eq!(explicit_sync.stats().in_flight_semaphores, 0);
    staging.unmap();
    drop(staging);
    explicit_sync.destroy();
}

#[test]
fn drm_loop_readiness_initial_reset_and_state_fallbacks() {
    let mut readiness = DrmLoopReadiness::initial();
    assert_eq!(readiness_tuple(readiness.take()), (true, true, true, true));

    let second = readiness.take();
    assert_eq!(readiness_tuple(second), (false, false, false, false));

    // Fallback predicates still trigger without FD readiness when state demands it.
    assert_eq!(
        (
            second.should_dispatch_wayland(true),
            second.should_dispatch_xwayland(true, false),
            second.should_dispatch_xwayland(false, true),
            second.should_poll_ipc(true),
        ),
        (true, true, true, true)
    );
}

#[test]
fn drm_loop_readiness_dispatches_only_ready_subsystems_from_calloop_fds() {
    use smithay::reexports::{
        calloop::EventLoop,
        rustix::{
            io::{read as rustix_read, write as rustix_write},
            pipe::pipe as rustix_pipe,
        },
    };

    let (listener_r, listener_w) = rustix_pipe().expect("listener pipe");
    let (wayland_r, wayland_w) = rustix_pipe().expect("wayland pipe");
    let (xwayland_r, xwayland_w) = rustix_pipe().expect("xwayland pipe");
    let (ipc_r, ipc_w) = rustix_pipe().expect("ipc pipe");

    let mut readiness = DrmLoopReadiness::default();
    let mut event_loop: EventLoop<'static, DrmLoopReadiness> =
        EventLoop::try_new().expect("create calloop EventLoop");
    let handle = event_loop.handle();
    register_readiness_pipe(&handle, &listener_r, DrmLoopReadiness::mark_listener_ready);
    register_readiness_pipe(&handle, &wayland_r, DrmLoopReadiness::mark_wayland_ready);
    register_readiness_pipe(&handle, &xwayland_r, DrmLoopReadiness::mark_xwayland_ready);
    register_readiness_pipe(&handle, &ipc_r, DrmLoopReadiness::mark_ipc_ready);

    // Idle wakeup -> zero subsystems dispatched.
    event_loop
        .dispatch(Some(Duration::ZERO), &mut readiness)
        .expect("idle");
    assert_eq!(readiness.take(), DrmLoopReadiness::default());

    // Signal only Wayland pipe -> ONLY wayland_ready fires (and repeats until drained).
    let mut buf = [0_u8; 4];
    assert_eq!(rustix_write(&wayland_w, &[1_u8]).expect("write wayland"), 1);
    event_loop
        .dispatch(Some(Duration::ZERO), &mut readiness)
        .expect("wl");
    assert_eq!(
        readiness_tuple(readiness.take()),
        (false, true, false, false)
    );
    event_loop
        .dispatch(Some(Duration::ZERO), &mut readiness)
        .expect("wl2");
    assert!(readiness.take().should_dispatch_wayland(false));
    assert_eq!(rustix_read(&wayland_r, &mut buf).expect("drain wl"), 1);

    // Signal listener + IPC simultaneously -> only listener and IPC fire.
    assert_eq!(
        rustix_write(&listener_w, &[1_u8]).expect("write listener"),
        1
    );
    assert_eq!(rustix_write(&ipc_w, &[1_u8]).expect("write ipc"), 1);
    event_loop
        .dispatch(Some(Duration::ZERO), &mut readiness)
        .expect("l+ipc");
    let snap = readiness.take();
    assert_eq!(
        (readiness_tuple(snap), snap.should_dispatch_wayland(true)),
        ((true, false, false, true), true)
    );
    assert_eq!(rustix_read(&listener_r, &mut buf).expect("drain l"), 1);
    assert_eq!(rustix_read(&ipc_r, &mut buf).expect("drain ipc"), 1);

    // Signal only XWayland pipe -> only XWayland fires; after drain, quiet again.
    assert_eq!(rustix_write(&xwayland_w, &[1_u8]).expect("write xwl"), 1);
    event_loop
        .dispatch(Some(Duration::ZERO), &mut readiness)
        .expect("xwl");
    assert_eq!(
        readiness_tuple(readiness.take()),
        (false, false, true, false)
    );
    assert_eq!(rustix_read(&xwayland_r, &mut buf).expect("drain xwl"), 1);
    event_loop
        .dispatch(Some(Duration::ZERO), &mut readiness)
        .expect("post");
    assert_eq!(readiness.take(), DrmLoopReadiness::default());
}

#[test]
fn late_latch_calloop_timer_arms_retargets_disarms_and_wakes_loop() {
    use std::time::Instant;

    use smithay::reexports::calloop::EventLoop;

    use super::LateLatchTimer;

    struct TimerHarness {
        timer: LateLatchTimer,
        fired_count: u32,
    }

    let mut event_loop: EventLoop<'static, TimerHarness> =
        EventLoop::try_new().expect("create calloop EventLoop");
    let handle = event_loop.handle();
    let mut harness = TimerHarness {
        timer: LateLatchTimer::new(),
        fired_count: 0,
    };

    // 1. Arm for a far deadline (60 ms), then verify idempotent sync with same deadline.
    let far = Instant::now() + Duration::from_millis(60);
    harness.timer.sync(&handle, Some(far), |h| {
        h.timer.clear_fired();
        h.fired_count += 1;
    });
    assert!(harness.timer.is_armed());
    assert_eq!(harness.timer.armed_deadline(), Some(far));
    harness.timer.sync(&handle, Some(far), |h| {
        h.timer.clear_fired();
        h.fired_count += 1;
    });
    assert_eq!(harness.timer.armed_deadline(), Some(far));

    // 2. Retarget to an earlier deadline (e.g. faster-refresh output becomes dirty: 2 ms).
    let earlier = Instant::now() + Duration::from_millis(2);
    harness.timer.sync(&handle, Some(earlier), |h| {
        h.timer.clear_fired();
        h.fired_count += 1;
    });
    assert_eq!(harness.timer.armed_deadline(), Some(earlier));

    // Dispatch with a long timeout (500 ms); the 2 ms late-latch timer must wake calloop
    // promptly well before 500 ms and clear its armed state.
    let dispatch_start = Instant::now();
    event_loop
        .dispatch(Some(Duration::from_millis(500)), &mut harness)
        .expect("dispatch calloop for late-latch timer");
    let elapsed = dispatch_start.elapsed();
    assert_eq!(harness.fired_count, 1);
    assert!(!harness.timer.is_armed());
    assert_eq!(harness.timer.armed_deadline(), None);
    assert!(
        elapsed < Duration::from_millis(150),
        "late-latch timer must wake calloop promptly, took {elapsed:?}"
    );

    // 3. Arm and then explicitly disarm (e.g. immediate bypass / PauseSession); callback must
    //    never fire.
    let canceled = Instant::now() + Duration::from_millis(2);
    harness.timer.sync(&handle, Some(canceled), |h| {
        h.timer.clear_fired();
        h.fired_count += 1;
    });
    assert!(harness.timer.is_armed());
    harness.timer.sync(&handle, None, |_| {});
    assert!(!harness.timer.is_armed());
    event_loop
        .dispatch(Some(Duration::from_millis(10)), &mut harness)
        .expect("dispatch after disarm");
    assert_eq!(harness.fired_count, 1);
}

#[test]
fn state_reload_shell_toml_from_paths_live_reloads_frame_scheduling_config() {
    use kylver_core::Size;

    use crate::{
        frame_scheduling::{FrameSchedulingConfig, FrameSchedulingMode},
        state::KylverState,
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let shell_toml = tmp.path().join("shell.toml");
    let kylver_toml = tmp.path().join("kylver.toml");
    std::fs::write(
        &shell_toml,
        "[compositor]\nframe_scheduling = \"immediate\"\nrender_margin_us = 1800\n",
    )
    .expect("write shell.toml");

    let display: smithay::reexports::wayland_server::Display<KylverState> =
        crate::backend::create_wayland_display().expect("create Wayland display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-test-sched-reload".to_owned(),
        Size::new(1920, 1080),
        true,
        None,
        None,
        None,
    )
    .expect("create KylverState");

    // Default is Adaptive + None.
    assert_eq!(
        state.frame_scheduling_config(),
        FrameSchedulingConfig::default()
    );

    // Reload from shell.toml -> Immediate + 1800 us.
    state.reload_shell_toml_from_paths(&[shell_toml.clone(), kylver_toml.clone()]);
    assert_eq!(
        state.frame_scheduling_config(),
        FrameSchedulingConfig {
            frame_scheduling: FrameSchedulingMode::Immediate,
            render_margin_us: Some(1_800),
        }
    );

    // User adds kylver.toml overriding mode back to Adaptive and clamping low margin to 500 us.
    std::fs::write(
        &kylver_toml,
        "frame_scheduling = \"adaptive\"\nrender_margin_us = 100\n",
    )
    .expect("write kylver.toml");
    state.reload_shell_toml_from_paths(&[shell_toml, kylver_toml]);
    assert_eq!(
        state.frame_scheduling_config(),
        FrameSchedulingConfig {
            frame_scheduling: FrameSchedulingMode::Adaptive,
            render_margin_us: Some(crate::frame_scheduling::MIN_RENDER_MARGIN_US),
        }
    );
}
