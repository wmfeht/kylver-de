// SPDX-License-Identifier: MIT

use super::*;
use kylver_gpu::wgpu;

fn setup_explicit_sync_state(
    name: &str,
) -> (
    Display<KylverState>,
    KylverState,
    StageBSceneHost,
    MemfdPanelHost,
) {
    let display: Display<KylverState> = Display::new().expect("display");
    let mut state = KylverState::new_with_theme_store(
        display.handle(),
        name.to_owned(),
        Size::new(64, 64),
        true,
        None,
        None,
        None,
        kylver_tokens::ThemeStore::new(SemanticTokens::dark_default()),
    )
    .expect("init state");
    state.headless_mode = true;
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let panel_host = MemfdPanelHost::new_internal_texture(ctx);
    let host = StageBSceneHost::new(panel_host.context()).expect("init StageBSceneHost");
    (display, state, host, panel_host)
}

fn render_with_release_sync(
    hosts: (&mut StageBSceneHost, &mut KylverState, &mut MemfdPanelHost),
    target: (&wgpu::Texture, &wgpu::TextureView, OutputRenderTargetSpec),
    opts: StageBRenderOptions,
    explicit_sync: &mut ExplicitSyncPool,
) -> Result<(StageBFrameReport, StageBExplicitSyncOutcome), GpuError> {
    let (host, state, panel_host) = hosts;
    let (tex, view, spec) = target;
    let mut outcome = StageBExplicitSyncOutcome::NotSignaled;
    let signal = explicit_sync
        .prepare_release_sync()
        .expect("prepare release sync");
    let report = host.render_output_frame_into_view_with_scanout(
        state,
        panel_host,
        view,
        Some(tex),
        wgpu::TextureFormat::Rgba8Unorm,
        spec,
        opts,
        StageBScanoutSubmission {
            contents: None,
            acquire_slot: None,
            release_slot: None,
            explicit_sync: Some(StageBExplicitSyncBatch {
                pool: explicit_sync,
                waits: Vec::new(),
                signal: Some(signal),
                outcome: &mut outcome,
            }),
            damage: None,
        },
    )?;
    Ok((report, outcome))
}

fn drain_explicit_sync_pool(
    explicit_sync: &mut ExplicitSyncPool,
    ctx: &VulkanHostContext,
    check_semaphores: bool,
) {
    for _ in 0..200 {
        let report = explicit_sync.reclaim_completed_with_report(ctx);
        assert!(report.polled_wgpu);
        let done = if check_semaphores {
            explicit_sync.stats().in_flight_semaphores == 0
        } else {
            explicit_sync.in_flight_batch_count() == 0
        };
        if done {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn wait_for_sync_slot_capacity(explicit_sync: &mut ExplicitSyncPool, ctx: &VulkanHostContext) {
    let mut wait_spins = 0_u32;
    while explicit_sync.in_flight_batch_count() >= 8 && wait_spins < 200 {
        std::thread::sleep(Duration::from_millis(1));
        let _ = explicit_sync.reclaim_completed_with_report(ctx);
        wait_spins += 1;
    }
}

fn assert_host_caches_empty(host: &StageBSceneHost) {
    let empty_flags = (
        host.dmabuf_cache.is_empty(),
        host.window_snapshots.is_empty(),
        host.crossfades.is_empty(),
        host.retired_surface_buffers.is_empty(),
        host.shm_commits.is_empty(),
        host.fallback_surfaces.is_empty(),
        host.deco_view_ids.is_empty(),
    );
    assert_eq!(empty_flags, (true, true, true, true, true, true, true));
}

#[test]
fn render_output_frame_into_view_with_scanout_reports_command_count_and_cancels_sync_on_error() {
    let _gpu = scene_gpu_guard();
    let (_display, mut state, mut host, mut panel_host) =
        setup_explicit_sync_state("kylver-scanout-submit-test");
    let mut explicit_sync = ExplicitSyncPool::with_max_pool_size(panel_host.context(), 4);
    let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC;
    let (tex, view) = create_offscreen_target(panel_host.context(), 64, 64, usage);
    let focused = state.core.focused_output();

    let (report, outcome) = render_with_release_sync(
        (&mut host, &mut state, &mut panel_host),
        (
            &tex,
            &view,
            OutputRenderTargetSpec::unscaled(focused, (64, 64)),
        ),
        StageBRenderOptions {
            include_cursor: false,
            ..StageBRenderOptions::display()
        },
        &mut explicit_sync,
    )
    .expect("render frame with scanout submission");
    assert_eq!(
        report.submitted_command_buffers, 1,
        "zero scanout/DMA-BUF barriers must submit only the scene CommandBuffer"
    );
    if explicit_sync.is_explicit() {
        assert!(
            matches!(
                outcome,
                StageBExplicitSyncOutcome::SyncFd(_) | StageBExplicitSyncOutcome::AlreadySignaled
            ),
            "explicit sync submission with release handle must report SyncFd or AlreadySignaled"
        );
        drain_explicit_sync_pool(&mut explicit_sync, panel_host.context(), true);
        assert_eq!(explicit_sync.stats().in_flight_semaphores, 0);
    } else {
        assert!(matches!(outcome, StageBExplicitSyncOutcome::NotSignaled));
    }

    let stats_before_err = explicit_sync.stats();
    let err = render_with_release_sync(
        (&mut host, &mut state, &mut panel_host),
        (
            &tex,
            &view,
            OutputRenderTargetSpec::unscaled(focused, (0, 64)),
        ),
        StageBRenderOptions::display(),
        &mut explicit_sync,
    );
    assert!(matches!(
        err,
        Err(GpuError::InvalidDimensions {
            width: 0,
            height: 64
        })
    ));
    assert_eq!(
        explicit_sync.stats().in_flight_semaphores,
        stats_before_err.in_flight_semaphores,
        "early render error must never leave unsubmitted semaphores in-flight"
    );
    assert_eq!(
        explicit_sync.stats().idle_semaphores,
        stats_before_err.idle_semaphores,
        "early render error must return unsubmitted release semaphore to idle"
    );
    explicit_sync.destroy();
}

#[test]
fn stage_b_sustained_composited_frame_loop_bounds_caches_and_explicit_sync_batches() {
    let _gpu = scene_gpu_guard();
    let (_display, mut state, mut host, mut panel_host) =
        setup_explicit_sync_state("kylver-sustained-loop-test");
    let mut explicit_sync = ExplicitSyncPool::with_max_pool_size(panel_host.context(), 8);
    let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC;
    let (tex, view) = create_offscreen_target(panel_host.context(), 64, 64, usage);
    let spec = OutputRenderTargetSpec::unscaled(state.core.focused_output(), (64, 64));

    let mut baseline = (0_usize, 0_usize);
    for frame_idx in 0_u32..160 {
        let reclaim = explicit_sync.reclaim_completed_with_report(panel_host.context());
        assert!(
            reclaim.polled_wgpu,
            "each composited frame tick must perform non-blocking wgpu maintenance polling"
        );
        wait_for_sync_slot_capacity(&mut explicit_sync, panel_host.context());

        let (report, _) = render_with_release_sync(
            (&mut host, &mut state, &mut panel_host),
            (&tex, &view, spec),
            StageBRenderOptions::display(),
            &mut explicit_sync,
        )
        .expect("render sustained frame");
        assert_eq!(report.submitted_command_buffers, 1);

        if frame_idx == 10 {
            baseline = (
                report.compositor_stats.cached_bind_groups,
                report.compositor_stats.uniform_slab_capacity,
            );
        } else if frame_idx > 10 {
            assert_eq!(
                (
                    report.compositor_stats.cached_bind_groups,
                    report.compositor_stats.uniform_slab_capacity,
                    report.compositor_stats.bind_groups_created_last_frame,
                ),
                (baseline.0, baseline.1, 0),
                "steady-state compositing must not grow bind groups or uniform slab"
            );
        }
        assert!(
            explicit_sync.in_flight_batch_count() <= 8,
            "explicit sync in-flight batches must remain bounded under sustained compositing"
        );
    }

    drain_explicit_sync_pool(&mut explicit_sync, panel_host.context(), false);
    assert_eq!(
        (
            explicit_sync.in_flight_batch_count(),
            explicit_sync.stats().in_flight_semaphores,
        ),
        (0, 0)
    );
    assert_host_caches_empty(&host);
    explicit_sync.destroy();
}
