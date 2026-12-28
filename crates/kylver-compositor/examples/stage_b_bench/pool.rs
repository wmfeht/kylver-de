// SPDX-License-Identifier: MIT

use super::*;
use kylver_gpu::wgpu;

// Suite 6: `MemfdPanelHost` Idle Renderer Pool & `DrmCtmController` Encoding

pub(super) fn bench_suite_6_pool_and_ctm(rows: &mut Vec<BenchRow>) {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext for Suite 6");
    let mut host = MemfdPanelHost::new_internal_texture(ctx);
    // Keep pool capped at 12 during active-reclaim benchmark so checkout reuses warm renderers.
    host.set_max_idle_renderers(12);

    let mut rings = seed_renderers(&mut host);
    bench_active_reclaim(rows, &mut host, &mut rings);
    // 6a-scan: Per-VSync steady-state scan across 12 registered panels (after capping pool to 4).
    host.set_max_idle_renderers(4);
    let samples_6a_scan = measure_samples(WARMUP_ITERS, MEASURED_ITERS, MICRO_BATCH, || {
        let reclaimed = host.reclaim_idle_renderers(black_box(120));
        black_box(reclaimed);
    });
    let stats_steady = host.memory_stats();
    rows.push(BenchRow::from_samples(
        (
            "6a'",
            "MemfdPanelHost::reclaim_idle_renderers (12 panels, steady scan)",
        ),
        format!("{WARMUP_ITERS}w + {MEASURED_ITERS}×{MICRO_BATCH}"),
        samples_6a_scan,
        format!(
            "panels={}, attached={}, pooled={}/{}",
            stats_steady.panel_count,
            stats_steady.attached_renderers,
            stats_steady.idle_pooled_renderers,
            stats_steady.max_idle_renderers
        ),
    ));

    // 6b. ColorTransformMatrix::from_kelvin(3400).to_drm_ctm_blob().
    let verify_blob = ColorTransformMatrix::from_kelvin(3400).to_drm_ctm_blob();
    assert_eq!(verify_blob.len(), 72);
    let samples_6b = measure_samples(WARMUP_ITERS, MEASURED_ITERS, MICRO_BATCH, || {
        let blob = ColorTransformMatrix::from_kelvin(black_box(3400)).to_drm_ctm_blob();
        black_box(blob);
    });
    rows.push(BenchRow::from_samples(
        (
            "6b",
            "ColorTransformMatrix::from_kelvin(3400).to_drm_ctm_blob()",
        ),
        format!("{WARMUP_ITERS}w + {MEASURED_ITERS}×{MICRO_BATCH}"),
        samples_6b,
        "72-byte Linux DRM S31.32 CTM blob",
    ));
}

fn seed_renderers(host: &mut MemfdPanelHost) -> Vec<DirectPanelRing> {
    let mut rings: Vec<DirectPanelRing> = Vec::with_capacity(12);
    for idx in 0..12_u64 {
        let key = format!("panel-{idx:02}");
        let ring = DirectPanelRing::register_and_seed(
            host,
            DirectPanelSpec {
                id: PanelId(idx + 1),
                key: &key,
                width: 320,
                height: 64,
                bg: Color {
                    r: 0.08,
                    g: 0.10,
                    b: 0.14,
                    a: 0.85,
                },
                accent: Color {
                    r: 0.30,
                    g: 0.65,
                    b: 0.95,
                    a: 1.0,
                },
                label: "PANEL",
                glass: PanelGlassSpec {
                    blur_px: 0,
                    opacity_u8: 220,
                },
            },
        );
        rings.push(ring);
    }

    // Encode all 12 panels once so all 12 allocate & attach a Rune Renderer.
    {
        let mut enc =
            host.context()
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("bench-suite6-seed"),
                });
        let encoded = host
            .encode_dirty_panels(&mut enc)
            .expect("encode 12 initial panels");
        assert_eq!(encoded, 12);
        let guards = host.take_pending_submit_guards();
        host.context().queue().submit(std::iter::once(enc.finish()));
        for guard in guards {
            guard.settle_submitted();
        }
        drain_gpu(host.context());
    }
    assert_eq!(host.memory_stats().attached_renderers, 12);
    rings
}

fn bench_active_reclaim(
    rows: &mut Vec<BenchRow>,
    host: &mut MemfdPanelHost,
    rings: &mut [DirectPanelRing],
) {
    // 6a-active: Reclaiming 12 attached renderers back into the idle pool.
    let mut active_reclaim_samples = Vec::with_capacity(HEAVY_GPU_ITERS);
    for iter in 0..(WARMUP_ITERS + HEAVY_GPU_ITERS) {
        // Re-attach renderers from warm pool via commit+encode before timing reclaim.
        if host.memory_stats().attached_renderers < 12 {
            reattach_renderers(host, rings);
        }
        for _ in 0..120 {
            host.advance_frame();
        }
        let t0 = Instant::now();
        let reclaimed = host.reclaim_idle_renderers(120);
        let elapsed_ns = t0.elapsed().as_nanos() as f64;
        assert_eq!(reclaimed, 12, "all 12 idle panels must be reclaimed");
        if iter >= WARMUP_ITERS {
            active_reclaim_samples.push(elapsed_ns);
        }
    }
    let stats_after_reclaim = host.memory_stats();
    rows.push(BenchRow::from_samples(
        (
            "6a",
            "MemfdPanelHost::reclaim_idle_renderers (12 active -> pool)",
        ),
        format!("{WARMUP_ITERS}w + {HEAVY_GPU_ITERS}"),
        active_reclaim_samples,
        format!(
            "reclaimed=12, attached={}, pooled={}",
            stats_after_reclaim.attached_renderers, stats_after_reclaim.idle_pooled_renderers
        ),
    ));
}

fn reattach_renderers(host: &mut MemfdPanelHost, rings: &mut [DirectPanelRing]) {
    host.advance_frame();
    for ring in rings {
        let slot = ring.next_seq & 1;
        let meta = ring.write_slot(slot, false, false);
        host.queue_commit(ring.id, meta)
            .expect("re-queue panel commit");
    }
    let mut enc = host
        .context()
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("bench-suite6-reattach"),
        });
    let _ = host
        .encode_dirty_panels(&mut enc)
        .expect("re-attach 12 renderers");
    drop(host.take_pending_submit_guards());
    drop(enc.finish());
}
