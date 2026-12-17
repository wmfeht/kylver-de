// SPDX-License-Identifier: MIT

use super::*;

// ============================================================================
// Suite 4: `BackdropBlurPipeline` Scissor-Clipped Frosted Glass (1920×1080)
// ============================================================================

pub(super) fn bench_suite_4_backdrop_blur(rows: &mut Vec<BenchRow>) {
    let out_w = 1920_u32;
    let out_h = 1080_u32;
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext for Suite 4");
    let mut blur = BackdropBlurPipeline::new();

    let (_src_tex, src_view) = create_target_texture(&ctx, "bench-blur-src", out_w, out_h);
    let (_dst_tex, dst_view) = create_target_texture(&ctx, "bench-blur-dst", out_w, out_h);

    let top_bar_region = BackdropBlurRegion {
        rect: Rect::new(0.0, 0.0, 1920.0, 34.0),
        corner_radius_px: 0.0,
        blur_px: 12,
        opacity_u8: 185,
        tint_rgba: [0.08, 0.10, 0.14, 0.55],
        shadow_radius_px: 0.0,
        shadow_offset: [0.0, 0.0],
        shadow_color: [0.0, 0.0, 0.0, 0.0],
    };
    let quick_settings_region = BackdropBlurRegion {
        rect: Rect::new(1544.0, 46.0, 360.0, 456.0),
        corner_radius_px: 14.0,
        blur_px: 16,
        opacity_u8: 200,
        tint_rgba: [0.09, 0.11, 0.16, 0.62],
        shadow_radius_px: 18.0,
        shadow_offset: [0.0, 6.0],
        shadow_color: [0.0, 0.0, 0.0, 0.35],
    };

    // Prime pipelines, half-res ping-pong scratch textures, and cached source bind group.
    let src_key = Some((1_u64, 1_u64));
    let mut bench = BlurBench {
        ctx: &ctx,
        blur: &mut blur,
        src_view: &src_view,
        dst_view: &dst_view,
        src_key,
        size: (out_w, out_h),
        top_bar_region: &top_bar_region,
        quick_settings_region: &quick_settings_region,
    };
    bench.prime();
    bench.cpu(rows);
    bench.gpu(rows);
}

struct BlurBench<'a> {
    ctx: &'a VulkanHostContext,
    blur: &'a mut BackdropBlurPipeline,
    src_view: &'a wgpu::TextureView,
    dst_view: &'a wgpu::TextureView,
    src_key: Option<(u64, u64)>,
    size: (u32, u32),
    top_bar_region: &'a BackdropBlurRegion,
    quick_settings_region: &'a BackdropBlurRegion,
}

impl BlurBench<'_> {
    fn prime(&mut self) {
        self.blur.begin_frame();
        let mut enc = self
            .ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("bench-blur-prime"),
            });
        self.encode(&mut enc, self.top_bar_region, "prime top-bar blur");
        self.encode(
            &mut enc,
            self.quick_settings_region,
            "prime quick-settings blur",
        );
        self.ctx.queue().submit(std::iter::once(enc.finish()));
        drain_gpu(self.ctx);
    }

    fn encode(
        &mut self,
        enc: &mut wgpu::CommandEncoder,
        region: &BackdropBlurRegion,
        message: &str,
    ) -> BlurPassStats {
        self.blur
            .encode_region_backdrop_cached(
                self.ctx,
                enc,
                self.src_view,
                self.src_key,
                self.dst_view,
                wgpu::TextureFormat::Rgba8Unorm,
                self.size,
                region,
            )
            .expect(message)
    }

    fn cpu(&mut self, rows: &mut Vec<BenchRow>) {
        // 4a. Pure CPU encode (NO submit / NO poll).
        let mut last_stats_4a = BlurPassStats::default();
        let samples_4a = measure_samples(WARMUP_ITERS, MEASURED_ITERS, 1, || {
            self.blur.begin_frame();
            let mut enc =
                self.ctx
                    .device()
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("bench-blur-cpu-encode"),
                    });
            let mut frame_stats = BlurPassStats::default();
            let s1 = self.encode(&mut enc, self.top_bar_region, "encode top-bar blur");
            let s2 = self.encode(
                &mut enc,
                self.quick_settings_region,
                "encode quick-settings blur",
            );
            frame_stats.accumulate(s1);
            frame_stats.accumulate(s2);
            let cmd = enc.finish();
            black_box(cmd);
            last_stats_4a = frame_stats;
        });
        assert_eq!(
            self.blur.source_bind_group_allocation_count(),
            1,
            "cached source bind group must allocate exactly once across steady-state CPU encode"
        );
        rows.push(BenchRow::from_samples(
("4a", "BackdropBlurPipeline CPU encode (1080p: top-bar + quick-settings)"),
        format!("{WARMUP_ITERS}w + {MEASURED_ITERS}"),
        samples_4a,
        format!(
            "no submit/poll, blur_passes={}, shadow_passes={}, ubuf_allocs={}, src_bg_allocs={}",
            last_stats_4a.blur_passes_executed,
            last_stats_4a.shadow_passes_executed,
            self.blur.uniform_buffer_allocation_count(),
            self.blur.source_bind_group_allocation_count()
        ),
    ));
    }

    fn gpu(&mut self, rows: &mut Vec<BenchRow>) {
        // 4b. Full llvmpipe submit + poll(Wait) (60 iterations).
        let mut last_stats_4b = BlurPassStats::default();
        let samples_4b = measure_samples(WARMUP_ITERS, HEAVY_GPU_ITERS, 1, || {
            self.blur.begin_frame();
            let mut enc =
                self.ctx
                    .device()
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("bench-blur-gpu"),
                    });
            let mut frame_stats = BlurPassStats::default();
            let s1 = self.encode(&mut enc, self.top_bar_region, "encode top-bar blur gpu");
            let s2 = self.encode(
                &mut enc,
                self.quick_settings_region,
                "encode quick-settings blur gpu",
            );
            frame_stats.accumulate(s1);
            frame_stats.accumulate(s2);
            let sub = self.ctx.queue().submit(std::iter::once(enc.finish()));
            self.ctx
                .device()
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(sub),
                    timeout: None,
                })
                .expect("poll blur submit");
            last_stats_4b = frame_stats;
        });
        assert_eq!(
            self.blur.source_bind_group_allocation_count(),
            1,
            "cached source bind group must allocate exactly once across full Suite 4 benchmark"
        );
        rows.push(BenchRow::from_samples(
("4b", "BackdropBlurPipeline submit + poll(Wait) (1080p llvmpipe)"),
        format!("{WARMUP_ITERS}w + {HEAVY_GPU_ITERS}"),
        samples_4b,
        format!(
            "coverage={:.2}%, scratch_allocs={}, src_bg_allocs={}, blur_passes={}, shadow_passes={}",
            last_stats_4b.blur_coverage_ratio() * 100.0,
            self.blur.scratch_allocation_count(),
            self.blur.source_bind_group_allocation_count(),
            last_stats_4b.blur_passes_executed,
            last_stats_4b.shadow_passes_executed
        ),
    ));
    }
}
