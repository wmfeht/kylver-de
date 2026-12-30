// SPDX-License-Identifier: MIT

use std::os::fd::AsFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::super::blit::{UNIFORM_RING_SLOTS, capture_blit_load_op};
use super::super::{
    AsyncDmabufBlitSubmission, CaptureBlitCacheStats, CaptureBlitStrategy, CaptureCropRect,
    CaptureDmabufTargetCache, CaptureSourceSurface, CaptureTargetPin,
    DEFAULT_CAPTURE_DMABUF_CACHE_CAPACITY, DmabufBlitRequest, DmabufCaptureBlitter,
    submit_dmabuf_blit_async,
};
use super::capture_context;
use super::pixels::read_raw_texture_bytes;
use crate::client_import::{ClientBufferId, DmabufPlaneDesc};
use crate::device::VulkanHostContext;
use crate::dmabuf_bridge::{
    CaptureTargetContents, DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR,
    ImportedCaptureTarget,
};
use crate::error::GpuError;
use crate::explicit_sync::{ExplicitSyncPool, SyncMode};
use crate::format_table::fourcc_to_client_format;
use crate::scanout_target::ScanoutDmabufDesc;
use crate::wgpu;

fn assert_send_sync<T: Send + Sync>() {}

fn linear_desc<'a>(
    width: u32,
    height: u32,
    fourcc: u32,
    modifier: u64,
    planes: &'a [DmabufPlaneDesc<'a>],
) -> ScanoutDmabufDesc<'a> {
    ScanoutDmabufDesc {
        width,
        height,
        fourcc,
        modifier,
        planes,
    }
}

fn upload_grid_rgba(ctx: &VulkanHostContext, width: u32, height: u32) -> wgpu::Texture {
    let tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("async-dmabuf-grid-src"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            pixels.extend_from_slice(&[(x * 13) as u8, (y * 29) as u8, ((x + y) * 7) as u8, 128]);
        }
    }
    ctx.queue().write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &pixels,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width * 4),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    tex
}

fn wait_for_submission(ctx: &VulkanHostContext, sub: &AsyncDmabufBlitSubmission) {
    if let Some(index) = sub.submission.clone() {
        ctx.device()
            .poll(wgpu::PollType::Wait {
                submission_index: Some(index),
                timeout: None,
            })
            .expect("wait for async blit submission");
    }
}

#[test]
fn target_cache_reuses_hits_evicts_lru_and_handles_evict_and_clear() {
    assert_send_sync::<CaptureTargetPin>();
    assert_eq!(DEFAULT_CAPTURE_DMABUF_CACHE_CAPACITY, 64);

    let ctx = VulkanHostContext::new_headless_fallback().expect("headless fallback");
    let dummy = std::fs::File::open("/dev/null").expect("open /dev/null");
    let plane = [DmabufPlaneDesc {
        fd: dummy.as_fd(),
        offset: 0,
        stride: 16 * 4,
    }];
    let desc = linear_desc(16, 16, DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR, &plane);
    let imports = AtomicUsize::new(0);
    let import_both = || {
        imports.fetch_add(1, Ordering::Relaxed);
        Ok(ImportedCaptureTarget::new_test(
            &ctx,
            (16, 16),
            (DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR),
            wgpu::TextureFormat::Rgba8Unorm,
            (true, true),
        ))
    };

    let mut cache = CaptureDmabufTargetCache::with_capacity(3);
    assert!(cache.is_empty());

    let pin_a = cache
        .get_or_import_with(ClientBufferId(1), &desc, true, import_both)
        .expect("import 1");
    let pin_a_hit = cache
        .get_or_import_with(ClientBufferId(1), &desc, false, import_both)
        .expect("hit 1 with different strategy");
    assert!(pin_a.ptr_eq(&pin_a_hit));
    assert_eq!(imports.load(Ordering::Relaxed), 1);

    let _ = cache
        .get_or_import_with(ClientBufferId(2), &desc, true, import_both)
        .expect("import 2");
    let _ = cache
        .get_or_import_with(ClientBufferId(3), &desc, true, import_both)
        .expect("import 3");
    // Refresh buffer 1 so buffer 2 becomes the LRU victim when inserting buffer 4.
    let _ = cache
        .get_or_import_with(ClientBufferId(1), &desc, true, import_both)
        .expect("refresh 1");
    let _ = cache
        .get_or_import_with(ClientBufferId(4), &desc, true, import_both)
        .expect("import 4 evicts 2");

    assert_eq!(
        cache.stats(),
        CaptureBlitCacheStats {
            hits: 2,
            misses: 4,
            evictions: 1,
            len: 3,
        }
    );

    // Buffer 2 must miss and re-import; buffer 1 must still hit.
    let _ = cache
        .get_or_import_with(ClientBufferId(1), &desc, true, import_both)
        .expect("buffer 1 still cached");
    assert_eq!(imports.load(Ordering::Relaxed), 4);

    assert_eq!(cache.evict_ids(&[ClientBufferId(1), ClientBufferId(99)]), 1);
    assert_eq!(cache.len(), 2);
    // Existing pin remains valid after eviction and clear.
    assert_eq!(pin_a.fourcc(), DRM_FORMAT_ABGR8888);
    assert_eq!(pin_a.modifier(), DRM_FORMAT_MOD_LINEAR);

    cache.clear();
    assert!(cache.is_empty());
    assert_eq!(pin_a_hit.dimensions(), (16, 16));
}

#[test]
fn target_cache_reimports_on_desc_or_capability_mismatch_without_thrashing_unavailable() {
    let ctx = VulkanHostContext::new_headless_fallback().expect("headless fallback");
    let dummy = std::fs::File::open("/dev/null").expect("open /dev/null");
    let plane = [DmabufPlaneDesc {
        fd: dummy.as_fd(),
        offset: 0,
        stride: 16 * 4,
    }];
    let desc_a = linear_desc(16, 16, DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR, &plane);
    let desc_b = linear_desc(16, 16, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR, &plane);
    let mut cache = CaptureDmabufTargetCache::new();
    let imports = AtomicUsize::new(0);

    // Seed a copy-only target; requesting render attachment (for_copy_dst=false) must re-import.
    let _ = cache
        .get_or_import_with(ClientBufferId(7), &desc_a, true, || {
            imports.fetch_add(1, Ordering::Relaxed);
            Ok(ImportedCaptureTarget::new_test(
                &ctx,
                (16, 16),
                (DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR),
                wgpu::TextureFormat::Rgba8Unorm,
                (true, false),
            ))
        })
        .expect("initial copy-only import");
    assert_eq!(imports.load(Ordering::Relaxed), 1);

    let _ = cache
        .get_or_import_with(ClientBufferId(7), &desc_a, false, || {
            imports.fetch_add(1, Ordering::Relaxed);
            Ok(ImportedCaptureTarget::new_test(
                &ctx,
                (16, 16),
                (DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR),
                wgpu::TextureFormat::Rgba8Unorm,
                (true, true),
            ))
        })
        .expect("re-import for render attachment");
    assert_eq!(imports.load(Ordering::Relaxed), 2);
    assert_eq!(cache.stats().evictions, 0);

    // Descriptor change (fourcc) must re-import.
    let _ = cache
        .get_or_import_with(ClientBufferId(7), &desc_b, false, || {
            imports.fetch_add(1, Ordering::Relaxed);
            Ok(ImportedCaptureTarget::new_test(
                &ctx,
                (16, 16),
                (DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR),
                wgpu::TextureFormat::Bgra8Unorm,
                (false, true),
            ))
        })
        .expect("re-import on fourcc mismatch");
    assert_eq!(imports.load(Ordering::Relaxed), 3);

    // When a driver refuses COPY_DST on a prefer_copy_dst=true import, subsequent calls hit cache.
    let _ = cache
        .get_or_import_with(ClientBufferId(8), &desc_a, true, || {
            imports.fetch_add(1, Ordering::Relaxed);
            Ok(ImportedCaptureTarget::new_test(
                &ctx,
                (16, 16),
                (DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR),
                wgpu::TextureFormat::Rgba8Unorm,
                (false, true),
            ))
        })
        .expect("import render-only fallback");
    let _ = cache
        .get_or_import_with(ClientBufferId(8), &desc_a, true, || {
            imports.fetch_add(1, Ordering::Relaxed);
            panic!("must not re-import when copy_dst was already probed unavailable");
        })
        .expect("cache hit after unavailable copy_dst");
    assert_eq!(imports.load(Ordering::Relaxed), 4);
    assert_eq!(cache.stats().hits, 1);
}

#[test]
fn load_op_and_dynamic_strategy_switching_and_preserve_contents_work_live() {
    assert!(matches!(
        capture_blit_load_op(CaptureTargetContents::Discard),
        wgpu::LoadOp::Clear(wgpu::Color::BLACK)
    ));
    assert!(matches!(
        capture_blit_load_op(CaptureTargetContents::Preserve),
        wgpu::LoadOp::Load
    ));

    let ctx = capture_context();
    if ctx.interop().is_none() || ctx.supports_dmabuf_export() {
        // Software Vulkan executes QUEUE_FAMILY_IGNORED live; hardware requires real DMA-BUF FDs.
        return;
    }

    let mut blitter = DmabufCaptureBlitter::new();
    let mut explicit_sync = ExplicitSyncPool::new(&ctx);
    let src = upload_grid_rgba(&ctx, 16, 16);
    let abgr = fourcc_to_client_format(DRM_FORMAT_ABGR8888).expect("AB24");
    let xbgr = fourcc_to_client_format(crate::format_table::DRM_FORMAT_XBGR8888).expect("XB24");
    let target = Arc::new(ImportedCaptureTarget::new_test(
        &ctx,
        (8, 8),
        (DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR),
        wgpu::TextureFormat::Rgba8Unorm,
        (true, true),
    ));
    let dummy = std::fs::File::open("/dev/null").expect("open /dev/null");
    let plane = [DmabufPlaneDesc {
        fd: dummy.as_fd(),
        offset: 0,
        stride: 8 * 4,
    }];

    // 1. DirectCopy with Discard.
    let copy_req = DmabufBlitRequest {
        source: CaptureSourceSurface::from_wgpu(&src, wgpu::TextureFormat::Rgba8Unorm, (16, 16)),
        crop: CaptureCropRect::new(2, 3, 8, 8),
        dst_buffer_id: Some(ClientBufferId(1)),
        dst: linear_desc(8, 8, DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR, &plane),
        contents: CaptureTargetContents::Discard,
        hdr_tonemap: None,
    };
    let enc_copy = blitter
        .encode_dmabuf_blit_with_pin(
            &ctx,
            &copy_req,
            CaptureTargetPin::new(Arc::clone(&target)),
            abgr,
        )
        .expect("encode DirectCopy");
    assert_eq!(enc_copy.report().strategy, CaptureBlitStrategy::DirectCopy);
    let sub_copy =
        submit_dmabuf_blit_async(&ctx, &mut explicit_sync, enc_copy, Vec::new()).expect("submit");
    wait_for_submission(&ctx, &sub_copy);
    let copy_bytes = read_raw_texture_bytes(&ctx, target.texture(), CaptureCropRect::full(8, 8));
    assert_eq!(&copy_bytes[0..4], &[26, 87, 35, 128]);

    // 2. Switch the same ImportedCaptureTarget dynamically to ShaderBlit with Preserve (LoadOp::Load).
    let shader_req = DmabufBlitRequest {
        source: CaptureSourceSurface::from_wgpu(&src, wgpu::TextureFormat::Rgba8Unorm, (16, 16)),
        crop: CaptureCropRect::new(4, 1, 8, 8),
        dst_buffer_id: Some(ClientBufferId(1)),
        dst: linear_desc(
            8,
            8,
            crate::format_table::DRM_FORMAT_XBGR8888,
            DRM_FORMAT_MOD_LINEAR,
            &plane,
        ),
        contents: CaptureTargetContents::Preserve,
        hdr_tonemap: None,
    };
    let enc_shader = blitter
        .encode_dmabuf_blit_with_pin(
            &ctx,
            &shader_req,
            CaptureTargetPin::new(Arc::clone(&target)),
            xbgr,
        )
        .expect("encode ShaderBlit Preserve");
    assert_eq!(
        enc_shader.report().strategy,
        CaptureBlitStrategy::ShaderBlit
    );
    let sub_shader =
        submit_dmabuf_blit_async(&ctx, &mut explicit_sync, enc_shader, Vec::new()).expect("submit");
    wait_for_submission(&ctx, &sub_shader);
    let shader_bytes = read_raw_texture_bytes(&ctx, target.texture(), CaptureCropRect::full(8, 8));
    assert_eq!(&shader_bytes[0..4], &[52, 29, 35, 255]);
    drop(sub_copy);
    drop(sub_shader);

    // 3. DirectCopy partial crop with Preserve keeps sentinel pixels untouched outside crop.
    let mut enc_clear = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("sentinel-clear"),
        });
    {
        let _pass = enc_clear.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("sentinel-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target.view(),
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: 1.0,
                        g: 0.0,
                        b: 0.0,
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }
    assert!(crate::dmabuf_bridge::record_capture_target_release(
        &ctx,
        &mut enc_clear,
        &target,
        false,
        CaptureTargetContents::Discard,
    ));
    let clear_sub = ctx.queue().submit([enc_clear.finish()]);
    ctx.device()
        .poll(wgpu::PollType::Wait {
            submission_index: Some(clear_sub),
            timeout: None,
        })
        .expect("sentinel clear wait");
    let partial_req = DmabufBlitRequest {
        crop: CaptureCropRect::new(0, 0, 4, 4),
        contents: CaptureTargetContents::Preserve,
        ..copy_req
    };
    let enc_partial = blitter
        .encode_dmabuf_blit_with_pin(
            &ctx,
            &partial_req,
            CaptureTargetPin::new(Arc::clone(&target)),
            abgr,
        )
        .expect("encode partial DirectCopy Preserve");
    let sub_partial = submit_dmabuf_blit_async(&ctx, &mut explicit_sync, enc_partial, Vec::new())
        .expect("submit partial");
    wait_for_submission(&ctx, &sub_partial);
    let partial_bytes = read_raw_texture_bytes(&ctx, target.texture(), CaptureCropRect::full(8, 8));
    assert_eq!(&partial_bytes[0..4], &[0, 0, 0, 128]);
    // Pixel (6, 6) outside the 4x4 copy must preserve the red sentinel.
    let sentinel_offset = (6 * 8 + 6) * 4;
    assert_eq!(
        &partial_bytes[sentinel_offset..sentinel_offset + 4],
        &[255, 0, 0, 255]
    );
}

#[test]
fn multi_blit_uniform_ring_and_overflow_isolate_all_submissions() {
    let ctx = capture_context();
    if ctx.interop().is_none() || ctx.supports_dmabuf_export() {
        return;
    }
    let total = UNIFORM_RING_SLOTS + 2;
    let src = upload_grid_rgba(&ctx, total as u32 + 4, 4);
    let xbgr = fourcc_to_client_format(crate::format_table::DRM_FORMAT_XBGR8888).expect("XB24");
    let dummy = std::fs::File::open("/dev/null").expect("open /dev/null");
    let plane = [DmabufPlaneDesc {
        fd: dummy.as_fd(),
        offset: 0,
        stride: 4 * 4,
    }];
    let mut blitter = DmabufCaptureBlitter::new();
    let mut explicit_sync = ExplicitSyncPool::new(&ctx);

    let mut targets = Vec::with_capacity(total);
    let mut encoded = Vec::with_capacity(total);
    for i in 0..total {
        let target = Arc::new(ImportedCaptureTarget::new_test(
            &ctx,
            (4, 4),
            (
                crate::format_table::DRM_FORMAT_XBGR8888,
                DRM_FORMAT_MOD_LINEAR,
            ),
            wgpu::TextureFormat::Rgba8Unorm,
            (false, true),
        ));
        let req = DmabufBlitRequest {
            source: CaptureSourceSurface::from_wgpu(
                &src,
                wgpu::TextureFormat::Rgba8Unorm,
                (total as u32 + 4, 4),
            ),
            crop: CaptureCropRect::new(i as u32, 0, 4, 4),
            dst_buffer_id: None,
            dst: linear_desc(
                4,
                4,
                crate::format_table::DRM_FORMAT_XBGR8888,
                DRM_FORMAT_MOD_LINEAR,
                &plane,
            ),
            contents: CaptureTargetContents::Discard,
            hdr_tonemap: None,
        };
        let cmd = blitter
            .encode_dmabuf_blit_with_pin(
                &ctx,
                &req,
                CaptureTargetPin::new(Arc::clone(&target)),
                xbgr,
            )
            .expect("encode shader blit");
        targets.push(target);
        encoded.push(cmd);
    }

    assert_eq!(
        blitter
            .pipelines
            .as_ref()
            .expect("pipelines initialized")
            .leased_uniform_slots(),
        UNIFORM_RING_SLOTS
    );

    let mut subs = Vec::with_capacity(total);
    for cmd in encoded {
        subs.push(
            submit_dmabuf_blit_async(&ctx, &mut explicit_sync, cmd, Vec::new())
                .expect("submit async blit"),
        );
    }
    if explicit_sync.mode() == SyncMode::ImplicitFallback {
        for sub in &subs {
            assert!(sub.submission.is_some());
            assert!(sub.release_sync_fd.is_none());
        }
    }
    if let Some(last) = subs.last() {
        wait_for_submission(&ctx, last);
    }
    for (i, target) in targets.iter().enumerate() {
        let bytes = read_raw_texture_bytes(&ctx, target.texture(), CaptureCropRect::full(4, 4));
        assert_eq!(
            &bytes[0..4],
            &[(i as u32 * 13) as u8, 0, (i as u32 * 7) as u8, 255],
            "uniform mismatch for blit {i}"
        );
    }

    drop(subs);
    assert_eq!(
        blitter
            .pipelines
            .as_ref()
            .expect("pipelines initialized")
            .leased_uniform_slots(),
        0
    );

    blitter.reset_for_gpu_lost();
    assert!(blitter.pipelines.is_none());
    assert_eq!(blitter.cache_stats().len, 0);
}

#[test]
fn async_submit_rejects_gpu_lost_and_external_only_source_cleanly() {
    let ctx = VulkanHostContext::new_headless_fallback().expect("headless fallback");
    let mut blitter = DmabufCaptureBlitter::new();
    let mut explicit_sync = ExplicitSyncPool::new(&ctx);
    let dummy = std::fs::File::open("/dev/null").expect("open /dev/null");
    let plane = [DmabufPlaneDesc {
        fd: dummy.as_fd(),
        offset: 0,
        stride: 8 * 4,
    }];
    let ext_req = DmabufBlitRequest {
        source: CaptureSourceSurface::from_dmabuf(super::super::CaptureSourceDmabuf {
            desc: linear_desc(8, 8, DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR, &plane),
            cache_key: 1,
            ready_sync_fd: None,
            source_transform: crate::direct_scanout::OutputTransform::Normal,
            transfer: crate::direct_scanout::ScanoutTransfer::Sdr,
        }),
        crop: CaptureCropRect::full(8, 8),
        dst_buffer_id: None,
        dst: linear_desc(8, 8, DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR, &plane),
        contents: CaptureTargetContents::Discard,
        hdr_tonemap: None,
    };
    assert!(matches!(
        blitter.encode_dmabuf_blit(&ctx, &ext_req),
        Err(GpuError::DmabufImport(_))
    ));

    let src = upload_grid_rgba(&ctx, 8, 8);
    let target = Arc::new(ImportedCaptureTarget::new_test(
        &ctx,
        (8, 8),
        (DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR),
        wgpu::TextureFormat::Rgba8Unorm,
        (true, true),
    ));
    let wgpu_req = DmabufBlitRequest {
        source: CaptureSourceSurface::from_wgpu(&src, wgpu::TextureFormat::Rgba8Unorm, (8, 8)),
        crop: CaptureCropRect::full(8, 8),
        dst_buffer_id: None,
        dst: linear_desc(8, 8, DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR, &plane),
        contents: CaptureTargetContents::Discard,
        hdr_tonemap: None,
    };
    let mut enc = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("lost-submit"),
        });
    enc.clear_texture(target.texture(), &wgpu::ImageSubresourceRange::default());
    let encoded = super::super::EncodedDmabufBlit {
        command_buffer: enc.finish(),
        target_pin: CaptureTargetPin::new(target),
        uniform_lease: None,
        report: super::super::CaptureBlitReport {
            strategy: CaptureBlitStrategy::DirectCopy,
            width: 8,
            height: 8,
            dst_fourcc: DRM_FORMAT_ABGR8888,
            dst_modifier: DRM_FORMAT_MOD_LINEAR,
        },
    };
    ctx.mark_lost();
    assert!(matches!(
        submit_dmabuf_blit_async(&ctx, &mut explicit_sync, encoded, Vec::new()),
        Err(GpuError::DeviceLost)
    ));
    assert!(matches!(
        blitter.encode_dmabuf_blit(&ctx, &wgpu_req),
        Err(GpuError::DeviceLost)
    ));
}
