// SPDX-License-Identifier: MIT

pub mod atlas_mirror;
pub mod backdrop_blur;
pub mod capture_context;
pub mod capture_readback;
pub mod client_import;
pub mod compositor;
pub mod decoration_host;
pub mod desktop_mesh;
pub mod device;
pub mod direct_scanout;
pub mod dmabuf_bridge;
pub mod error;
pub mod explicit_sync;
pub mod format_table;
pub mod gradient_ring;
pub mod image_atlas_mirror;
pub mod panel_host;
pub mod plasma_border;
pub mod scanout_target;
pub mod transfer;

pub use rune::wgpu;

pub use atlas_mirror::{ATLAS_PAGE_MAX_HEIGHT, ATLAS_PAGE_WIDTH, ATLAS_START_ROWS, MirrorAtlas};
pub use backdrop_blur::{
    BackdropBlurPipeline, BackdropBlurRegion, BackdropCacheKey, BackdropContentFingerprint,
    BlurColorTarget, BlurPassStats, CachedBackdropQuad, CachedBlurredTexture, MAX_BLUR_RADIUS_PX,
    MAX_SHADOW_RADIUS_PX, backdrop_blur_halo_px, compute_scissor_rect,
    logical_rect_to_physical_transformed,
};
pub use capture_context::{
    CAPTURE_FUSED_WGSL, CaptureContextCapabilities, CaptureContextSubmission,
    DEFAULT_CAPTURE_CONTEXT_CACHE_CAPACITY, DEFAULT_RECORDING_RING_SLOTS, ExportedPlanarDmabuf,
    FUSED_COLOR_HDR_TO_PQ10, FUSED_COLOR_HDR_TO_SDR, FUSED_COLOR_PASSTHROUGH,
    FUSED_FILTER_AREA_DOWNSCALE, FUSED_FILTER_BILINEAR, FUSED_FILTER_NEAREST_1TO1,
    FUSED_FLAG_CURSOR_PREMULTIPLIED, FUSED_FLAG_CURSOR_SDR_TO_LINEAR, FUSED_FLAG_ENCODE_SRGB,
    FUSED_FLAG_FORCE_OPAQUE, FUSED_FLAG_FULL_RANGE_YUV, FUSED_FLAG_HAS_CURSOR,
    FUSED_FLAG_PRESERVE_CONTENTS, FUSED_FLAG_SRC_PQ10, FUSED_FLAG_SRC_SWAP_RB, FUSED_FLAG_SWAP_RB,
    FusedBlitParams, FusedBlitReport, FusedCaptureUniforms, FusedShaderVariant, HDR_COMMON_WGSL,
    ImportedCaptureImage, RecordingRingPool, RecordingRingSlot, VulkanCaptureContext,
    build_fused_capture_wgsl, compile_fused_capture_spv,
};
pub use capture_readback::{
    AsyncCaptureReadback, AsyncDmabufBlitSubmission, BLIT_FLAG_SRC_PQ10, BLIT_FLAG_SRC_SWAP_RB,
    CAPTURE_BLIT_WGSL, CaptureBlitCacheStats, CaptureBlitPlan, CaptureBlitReport,
    CaptureBlitStrategy, CaptureColorTransform, CaptureCropRect, CaptureDmabufFormat,
    CaptureDmabufTargetCache, CapturePixelFormat, CaptureReadbackF16Result, CaptureReadbackResult,
    CaptureSlotTicket, CaptureSourceDmabuf, CaptureSourceSurface, CaptureTargetPin,
    DEFAULT_CAPTURE_DMABUF_CACHE_CAPACITY, DEFAULT_CAPTURE_SLOT_COUNT, DmabufBlitRequest,
    DmabufCaptureBlitter, EncodedDmabufBlit, HdrCaptureTonemapParams, MappedCaptureFrame,
    aligned_bytes_per_row, aligned_bytes_per_row_for_bpp, capture_dmabuf_formats_from_modifiers,
    capture_dmabuf_formats_from_storage_modifiers, is_hdr_capture_dmabuf_fourcc,
    is_supported_capture_dmabuf_fourcc, select_capture_blit_plan, should_use_fused_capture_context,
    src_fourcc_swaps_rb, submit_dmabuf_blit_async, validate_capture_dmabuf_desc,
    validate_capture_dmabuf_desc_scalable, validate_planar_capture_dmabuf_desc,
};
pub use client_import::{
    ClientBufferId, ClientDmabufDesc, DEFAULT_SINGLE_PIXEL_CACHE_CAPACITY, DmabufImportCache,
    DmabufPlaneDesc, ImportedClientTexture, MAX_DMABUF_PLANES, ShmTextureCache,
    SinglePixelTextureCache, encode_foreign_queue_acquire, encode_foreign_queue_release,
    foreign_queue_acquire_barrier, foreign_queue_release_barrier, record_foreign_queue_acquire,
    record_foreign_queue_release,
};
pub use compositor::{
    ALPHA_MODE_PREMULTIPLIED_ELECTRICAL, ALPHA_MODE_PREMULTIPLIED_OPTICAL, ALPHA_MODE_STRAIGHT,
    COLOR_FLAG_ALPHA_MODE_MASK, COLOR_FLAG_CALIBRATED_SDR_LINEAR_BT2020,
    COLOR_FLAG_GAMUT_INTENT_RELATIVE, COLOR_FLAG_HDR_PASSTHROUGH_UNCLIPPED,
    COLOR_FLAG_LIMITED_RANGE, COLOR_FLAG_OUTPUT_IS_SDR, COLOR_FLAG_TARGET_IS_SRGB_FORMAT,
    COLOR_MATRIX_WGSL, CalibrationPatchParams, ColorMatrixPass, ColorMatrixUniforms,
    DEFAULT_EXT_LINEAR_PRIMARY_MAX_NITS, ExternalTextureRef, FLAG_CALIBRATION_LUT_ACTIVE,
    FLAG_LUT_OUTPUT_IS_ENCODED, FLAG_LUT_TETRAHEDRAL, FLAG_RAW_PATCH_BYPASS, HDR_OUTPUT_WGSL,
    HDR_TONE_MAP_BT2390_EETF, HDR_TONE_MAP_HARD_CLIP, HDR_TONE_MAP_PASSTHROUGH,
    HDR_TONE_MAP_SPLINE_ROLLOFF, HdrOutputCalibration, HdrOutputEncodeOptions,
    HdrOutputEncodeParams, HdrOutputEncodePass, HdrOutputEncodeTarget, HdrOutputUniforms,
    HdrQuadUniforms, ICC_CACHE_CAPACITY, ICC_LUT_3D_SIZE, ICC_TRC_TABLE_LEN,
    INPUT_KIND_DESKTOP_CHROME_SDR, INPUT_KIND_EXT_LINEAR, INPUT_KIND_HLG, INPUT_KIND_ICC_LUT_3D,
    INPUT_KIND_ICC_MATRIX_TRC, INPUT_KIND_LINEAR_BT2020_PASSTHROUGH, INPUT_KIND_PQ, INPUT_KIND_SDR,
    ITM_MODE_AUTO_HDR, ITM_MODE_HIGHLIGHT_ROLLOUT, ITM_MODE_OFF, IccCacheStats, IccProfilePayload,
    IccProfileUpload, LIMITED_RANGE_8BIT_OFFSET, LIMITED_RANGE_8BIT_SCALE,
    LIMITED_RANGE_10BIT_OFFSET, LIMITED_RANGE_10BIT_SCALE, LUT_SHAPER_MODE_MASK,
    LUT_SHAPER_MODE_SHIFT, LutShaperMode, OutputLutDescriptor, OutputLutUpload, OutputNdcBasis,
    OutputTargetEncoding, PhysicalRect, QuadColorUniforms, RoundedClipRect, SCENE_HDR_WGSL,
    SCENE_WGSL, SDR_EOTF_BT1886, SDR_EOTF_GAMMA22, SDR_EOTF_GAMMA24, SDR_EOTF_POWER,
    SDR_EOTF_SRGB_PIECEWISE, SceneCompositor, SceneCompositorStats, SceneFrame, SceneItem,
    SceneLoadOp, ScenePipelineMode, SceneQuad, SceneQuadFlags, SceneResources, SceneTextureKey,
    SsdDrawItem, compute_calibration_patch_rect, compute_output_ndc_basis, f16_to_f32,
    hidpi_ssd_surface_size, is_identity_color_matrix, linearize_clear_color,
    readback_texture_rgb10a2, readback_texture_rgba, readback_texture_rgba_f32,
    sanitize_scissor_rects, unpack_rgb10a2,
};
pub use decoration_host::{
    BorderOverlayEffects, DecorationDrawOutput, DecorationRenderHost, DecorationSurfaceId,
    OverviewTextSurface, WindowFullFrameDraw,
};
pub use desktop_mesh::{
    DESKTOP_MESH_WGSL, DesktopMeshHost, DesktopMeshPipeline, DesktopPanelDrawTarget,
    DesktopTrackSampleOutcome, GroupCompositePipeline, GroupDrawContext, GroupDrawParams,
    GroupScissorRect, IsolatedGroupTarget, IsolatedGroupTargetPool,
    MAX_ISOLATED_TARGET_BYTES_PER_OUTPUT, MeshCellCoeffs, MeshCellUniform, MeshClipSpec,
    MeshDrawSpec, RetainedDesktopPlane, RetainedMeshEntry, build_cell_uniforms,
    build_validated_mesh_grid, clip_coverage, composite_group_layers, compute_group_scissor,
    encode_srgba8_widget_dither, eval_mesh_cell_fragment_linear, isolated_target_byte_size,
    smoothstep_unit, solve_cell_uv_cpu, union_wire_rect,
};
pub use device::{
    AmdModifierInfo, CaptureFormatModifier, CompositorQueuePriority, DRM_FORMAT_MOD_VENDOR_AMD,
    DrmFormatModifier, DrmNodeId, TransferFormatFeatures, VulkanAdapterPolicy,
    VulkanHostCapabilities, VulkanHostContext, VulkanInteropHandles, decode_amd_modifier,
    describe_drm_modifier,
};
pub use direct_scanout::{
    DirectScanoutDecision, DirectScanoutFallbackReason, DirectScanoutStats,
    HardwareCursorCandidate, HardwareCursorCaps, MultiPlaneScanoutDecision, OutputScanoutCaps,
    OutputTransform, OverlayBlocker, OverlayBlockerKind, OverlayPlaneAssignment, OverlayPlaneCaps,
    OverlayPromotionCandidate, ScanoutCandidateSurface, ScanoutFormatModifier, ScanoutPrimaries,
    ScanoutTransfer, TearingPolicy, evaluate_direct_scanout, evaluate_hardware_cursor,
    evaluate_multi_plane_scanout, fullscreen_tolerance_for_scale,
};
pub use dmabuf_bridge::{
    CaptureModifierCaps, CaptureTargetContents, DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888,
    DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DmabufPanelTarget, ExportedDmabuf,
    ExportedHdrSceneSlot, HDR_SCENE_SLOT_FORMAT, PackedRecordingRingPool, PackedRecordingRingSlot,
    PanelRenderOutput, PanelRenderTarget, capture_dst_acquire_barrier,
    capture_dst_acquire_barrier_with_contents, capture_dst_release_barrier,
    encode_hdr_scene_acquire, encode_hdr_scene_release, record_hdr_scene_acquire,
    record_hdr_scene_release, validate_capture_modifier_props, wgpu_format_to_vk_and_drm,
};
pub use error::GpuError;
pub use explicit_sync::{
    AcquireSyncHandle, DEFAULT_MAX_SYNC_POOL_SIZE, ExplicitSyncPool, ReclaimReport,
    ReleaseSyncHandle, SyncMode, SyncPoolStats, WgpuSyncSubmitResult,
};
pub use format_table::{
    CLIENT_FORMAT_TABLE, ClientFormatInfo, DRM_FORMAT_ABGR2101010, DRM_FORMAT_ABGR16161616F,
    DRM_FORMAT_ARGB2101010, DRM_FORMAT_NV12, DRM_FORMAT_P010, DRM_FORMAT_XBGR8888,
    DRM_FORMAT_XBGR2101010, DRM_FORMAT_XBGR16161616F, DRM_FORMAT_XRGB8888, DRM_FORMAT_XRGB2101010,
    NV12_CAPTURE_FORMAT_INFO, P010_UINT_CAPTURE_FORMAT_INFO, P010_UNORM_CAPTURE_FORMAT_INFO,
    P010StorageKind, PLANAR_LINEAR_PITCH_ALIGN, PlanarBufferLayout, PlanarCaptureFormatInfo,
    PlanarPlaneLayout, ShmPixelFormat, WL_SHM_FORMAT_ARGB8888, WL_SHM_FORMAT_XRGB8888,
    align_up_u32, compute_aliased_linear_planar_layout, fourcc_is_10bit, fourcc_is_opaque,
    fourcc_to_client_format, fourcc_to_planar_capture_format, is_planar_capture_fourcc,
    opaque_companion_fourcc, planar_capture_plane_dimensions, vk_format_to_client_format,
    wgpu_format_to_client_format, wgpu_format_to_fourcc,
};
pub use gradient_ring::GradientRingDraw;
pub use image_atlas_mirror::MirrorImageAtlas;
pub use panel_host::{
    DEFAULT_MAX_IDLE_RENDERERS, DesktopPanelEncodeReq, MemfdPanelHost, MemfdPanelSurface,
    PanelHostMemoryStats, PanelId, PanelTargetMode,
};
pub use plasma_border::{BorderFxKind, PlasmaBorderDraw};
pub use scanout_target::{
    ScanoutContents, ScanoutCpuFallback, ScanoutDmabufDesc, ScanoutModifierCaps, ScanoutSlot,
    ScanoutSwapchain, copy_packed_pixels_to_strided, encode_composited_acquire_barriers,
    encode_composited_release_barriers, encode_scanout_acquire, encode_scanout_release,
    encode_scanout_restore_color_target, record_composited_acquire_barriers,
    record_composited_release_barriers, record_scanout_acquire, record_scanout_release,
    scanout_acquire_barrier, scanout_release_barrier, transition_texture_to_color_target,
    validate_scanout_modifier_props,
};
pub use transfer::{
    CopyBarrierTargets, CopyExecutionRequest, CrossGpuPresentationTier, CrossGpuProbeCaps,
    CrossGpuStagingRing, CrossGpuStagingSlot, DamageAgeTracker, ExportedLinearImage,
    ForeignCopyError, ForeignCopyRequest, ForeignCopyResult, ImportedScanoutImage, LinearImageSpec,
    STAGING_ROW_PITCH_ALIGN, SlotCopyBarrierPlan, StagingAcquireSpec, StagingAllocationSide,
    StagingFormatChoice, StagingFormatRequest, StagingReuseAction, StagingSlotLease,
    SyncFdPollStatus, TemporarySemaphoreOutcome, TransferCopyMode, TransferDmabufDesc,
    TransferRect, VulkanTransferContext, ZeroCopyVariant, align_linear_row_pitch,
    build_linear_staging_plane_layout, build_linear_staging_plane_layout_with_offset,
    choose_cross_gpu_tier, choose_staging_allocation_side, encode_staging_acquire_on_render,
    encode_staging_release_on_render, evaluate_staging_reuse, handle_temporary_sync_fd_submit,
    poll_sync_fd_status, resolve_external_queue_family, select_foreign_copy_linear_pitch,
    select_staging_fourcc, select_transfer_copy_mode, staging_acquire_barrier_on_render,
    staging_release_barrier_on_render, wait_sync_fd_blocking,
};

#[cfg(test)]
mod tests {
    use crate::wgpu;
    mod atlas;
    mod decorations;
    mod panel;
    mod panel_host;
    mod shadows;

    use std::mem::size_of;

    use super::{
        DRM_FORMAT_ABGR8888, DRM_FORMAT_ABGR16161616F, DRM_FORMAT_ARGB8888, GpuError,
        wgpu_format_to_vk_and_drm,
    };
    use ash::vk;
    use kylver_protocol::shm_ring::INSTANCE_BYTE_SIZE;
    use rune::render::{Instance, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR};

    #[test]
    fn instance_size_matches_protocol_wire_abi() {
        const {
            assert!(size_of::<Instance>() == INSTANCE_BYTE_SIZE);
        }
        assert_eq!(size_of::<Instance>(), INSTANCE_BYTE_SIZE);
    }

    #[test]
    fn wgpu_format_to_vk_and_drm_maps_supported_formats_consistently() {
        for (format, vk_format, fourcc, message) in [
            (
                wgpu::TextureFormat::Rgba8Unorm,
                vk::Format::R8G8B8A8_UNORM,
                DRM_FORMAT_ABGR8888,
                "Rgba8Unorm must map",
            ),
            (
                wgpu::TextureFormat::Rgba8UnormSrgb,
                vk::Format::R8G8B8A8_SRGB,
                DRM_FORMAT_ABGR8888,
                "Rgba8UnormSrgb must map",
            ),
            (
                wgpu::TextureFormat::Bgra8Unorm,
                vk::Format::B8G8R8A8_UNORM,
                DRM_FORMAT_ARGB8888,
                "Bgra8Unorm must map",
            ),
            (
                wgpu::TextureFormat::Bgra8UnormSrgb,
                vk::Format::B8G8R8A8_SRGB,
                DRM_FORMAT_ARGB8888,
                "Bgra8UnormSrgb must map",
            ),
            (
                wgpu::TextureFormat::Rgba16Float,
                vk::Format::R16G16B16A16_SFLOAT,
                DRM_FORMAT_ABGR16161616F,
                "Rgba16Float must map",
            ),
        ] {
            assert_eq!(
                wgpu_format_to_vk_and_drm(format).expect(message),
                (vk_format, fourcc)
            );
        }
        check_offscreen_formats();

        assert!(matches!(
            wgpu_format_to_vk_and_drm(wgpu::TextureFormat::Rgba32Float),
            Err(GpuError::DmabufExport(_))
        ));
    }

    fn check_offscreen_formats() {
        // Verify Rune's active OFFSCREEN_FORMAT and OFFSCREEN_FORMAT_LINEAR both map cleanly.
        assert_eq!(OFFSCREEN_FORMAT, wgpu::TextureFormat::Rgba8Unorm);
        assert_eq!(
            wgpu_format_to_vk_and_drm(OFFSCREEN_FORMAT).expect("OFFSCREEN_FORMAT must map"),
            (vk::Format::R8G8B8A8_UNORM, DRM_FORMAT_ABGR8888)
        );
        assert_eq!(OFFSCREEN_FORMAT_LINEAR, wgpu::TextureFormat::Rgba8UnormSrgb);
        assert_eq!(
            wgpu_format_to_vk_and_drm(OFFSCREEN_FORMAT_LINEAR)
                .expect("OFFSCREEN_FORMAT_LINEAR must map"),
            (vk::Format::R8G8B8A8_SRGB, DRM_FORMAT_ABGR8888)
        );
    }

    #[test]
    fn stage_b_gpu_error_variants_format_cleanly() {
        let cases = [
            (
                GpuError::DmabufImport("bad modifier".to_owned()),
                "DMA-BUF import failed: bad modifier",
            ),
            (
                GpuError::SyncObj("invalid timeline point".to_owned()),
                "explicit sync error: invalid timeline point",
            ),
            (
                GpuError::ShaderCompile("wgsl parse error".to_owned()),
                "shader compilation failed: wgsl parse error",
            ),
            (
                GpuError::SurfacePresent("surface outdated".to_owned()),
                "surface presentation failed: surface outdated",
            ),
            (
                GpuError::ScanoutTarget("unsupported modifier".to_owned()),
                "DRM scanout target error: unsupported modifier",
            ),
        ];

        for (err, expected) in cases {
            assert_eq!(err.to_string(), expected);
        }
    }
}
