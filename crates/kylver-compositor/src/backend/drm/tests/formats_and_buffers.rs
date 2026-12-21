// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn drm_node_id_extraction_decodes_primary_and_render_rdevs() {
    let card0 = makedev(226, 0);
    assert_eq!(drm_node_id_from_rdev(card0), DrmNodeId::new(226, 0));

    let render128 = makedev(226, 128);
    assert_eq!(drm_node_id_from_rdev(render128), DrmNodeId::new(226, 128));

    let card1 = makedev(226, 1);
    assert_eq!(drm_node_id_from_rdev(card1), DrmNodeId::new(226, 1));
}

#[test]
fn negotiate_scanout_format_intersects_plane_and_vulkan_renderable_modifiers() {
    let tiled_mod: u64 = 0x0200_0000_0000_0001;
    let sample_only_mod: u64 = 0x0200_0000_0000_0002;

    let plane_formats = vec![
        ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
        ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, tiled_mod),
        ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, sample_only_mod),
    ];
    let vulkan_mods = vec![
        DrmFormatModifier {
            fourcc: DRM_FORMAT_XRGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: true,
        },
        DrmFormatModifier {
            fourcc: DRM_FORMAT_XRGB8888,
            modifier: tiled_mod,
            sampleable: true,
            renderable: true,
        },
        DrmFormatModifier {
            fourcc: DRM_FORMAT_XRGB8888,
            modifier: sample_only_mod,
            sampleable: true,
            renderable: false,
        },
    ];

    let selected = negotiate_scanout_format(&plane_formats, &vulkan_mods, true);
    assert_eq!(
        selected,
        ScanoutFormatSelection {
            fourcc: Fourcc::Xrgb8888,
            // Explicit tiled modifier must sort ahead of LINEAR; non-renderable modifier
            // must be excluded.
            modifiers: vec![Modifier::from(tiled_mod), Modifier::Linear],
            use_opaque: false,
        }
    );
}

#[test]
fn negotiate_scanout_format_handles_implicit_and_software_fallbacks() {
    // Plane exposes only implicit DRM_FORMAT_MOD_INVALID while Vulkan exposes LINEAR.
    let plane_implicit = vec![ScanoutFormatModifier::new(
        DRM_FORMAT_XBGR8888,
        DRM_FORMAT_MOD_INVALID,
    )];
    let vk_linear = vec![DrmFormatModifier {
        fourcc: DRM_FORMAT_XBGR8888,
        modifier: DRM_FORMAT_MOD_LINEAR,
        sampleable: true,
        renderable: true,
    }];
    let selected_implicit = negotiate_scanout_format(&plane_implicit, &vk_linear, true);
    assert_eq!(
        selected_implicit,
        ScanoutFormatSelection {
            fourcc: Fourcc::Xbgr8888,
            modifiers: vec![Modifier::Invalid],
            use_opaque: false,
        }
    );

    // Software Vulkan (`supports_dmabuf_export = false`) selects first supported FourCC with
    // Linear/Invalid fallback even when Vulkan modifier list is empty.
    let plane_argb = vec![ScanoutFormatModifier::new(
        DRM_FORMAT_ARGB8888,
        DRM_FORMAT_MOD_LINEAR,
    )];
    let selected_sw = negotiate_scanout_format(&plane_argb, &[], false);
    assert_eq!(
        selected_sw,
        ScanoutFormatSelection {
            fourcc: Fourcc::Argb8888,
            modifiers: vec![Modifier::Linear, Modifier::Invalid],
            use_opaque: false,
        }
    );

    // Empty plane format table degrades cleanly to Xrgb8888 Linear/Invalid.
    let selected_empty = negotiate_scanout_format(&[], &[], true);
    assert_eq!(
        selected_empty,
        ScanoutFormatSelection {
            fourcc: Fourcc::Xrgb8888,
            modifiers: vec![Modifier::Linear, Modifier::Invalid],
            use_opaque: false,
        }
    );
}

#[test]
fn is_intel_ccs_modifier_matches_all_intel_ccs_codes_and_preserves_others() {
    // Named drm-fourcc 2.2.0 Intel CCS variants match our canonical u64 constants.
    assert_eq!(
        u64::from(Modifier::I915_y_tiled_ccs),
        I915_FORMAT_MOD_Y_TILED_CCS
    );
    assert_eq!(
        u64::from(Modifier::I915_y_tiled_gen12_rc_ccs),
        I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS
    );
    assert_eq!(
        u64::from(Modifier::I915_y_tiled_gen12_mc_ccs),
        I915_FORMAT_MOD_Y_TILED_GEN12_MC_CCS
    );

    let all_intel_ccs = [
        I915_FORMAT_MOD_Y_TILED_CCS,
        I915_FORMAT_MOD_YF_TILED_CCS,
        I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS,
        I915_FORMAT_MOD_Y_TILED_GEN12_MC_CCS,
        I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS_CC,
        I915_FORMAT_MOD_4_TILED_DG2_RC_CCS,
        I915_FORMAT_MOD_4_TILED_DG2_MC_CCS,
        I915_FORMAT_MOD_4_TILED_DG2_RC_CCS_CC,
        I915_FORMAT_MOD_4_TILED_MTL_RC_CCS,
        I915_FORMAT_MOD_4_TILED_MTL_MC_CCS,
        I915_FORMAT_MOD_4_TILED_MTL_RC_CCS_CC,
        I915_FORMAT_MOD_4_TILED_LNL_CCS,
        I915_FORMAT_MOD_4_TILED_BMG_CCS,
    ];
    for modifier in all_intel_ccs {
        assert!(
            is_intel_ccs_modifier(modifier),
            "expected Intel CCS modifier {modifier:#018x} to be filtered"
        );
    }

    // Non-CCS Intel tiling modifiers, Linear/Invalid, and other vendors must be preserved.
    let i915_yf_tiled = intel_drm_modifier(3);
    let i915_4_tiled = intel_drm_modifier(9);
    let amd_same_low_bits: u64 = 0x0200_0000_0000_0004;
    let preserved = [
        DRM_FORMAT_MOD_LINEAR,
        DRM_FORMAT_MOD_INVALID,
        u64::from(Modifier::I915_x_tiled),
        u64::from(Modifier::I915_y_tiled),
        i915_yf_tiled,
        i915_4_tiled,
        amd_same_low_bits,
        u64::from(Modifier::Nvidia_16bx2_block_four_gob),
        u64::from(Modifier::Nvidia_tegra_tiled),
        u64::from(Modifier::Broadcom_uif),
        u64::from(Modifier::Qcom_compressed),
    ];
    for modifier in preserved {
        assert!(
            !is_intel_ccs_modifier(modifier),
            "expected non-Intel-CCS modifier {modifier:#018x} to be preserved"
        );
    }
}

#[test]
fn negotiate_scanout_format_filters_intel_ccs_modifiers_preserving_tiled_and_linear() {
    let i915_4_tiled = intel_drm_modifier(9);
    let shared_mods = [
        DRM_FORMAT_MOD_LINEAR,
        u64::from(Modifier::I915_y_tiled_ccs),
        I915_FORMAT_MOD_YF_TILED_CCS,
        u64::from(Modifier::I915_y_tiled_gen12_rc_ccs),
        u64::from(Modifier::I915_y_tiled_gen12_mc_ccs),
        I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS_CC,
        I915_FORMAT_MOD_4_TILED_DG2_RC_CCS,
        I915_FORMAT_MOD_4_TILED_MTL_RC_CCS_CC,
        I915_FORMAT_MOD_4_TILED_LNL_CCS,
        I915_FORMAT_MOD_4_TILED_BMG_CCS,
        u64::from(Modifier::I915_x_tiled),
        u64::from(Modifier::I915_y_tiled),
        i915_4_tiled,
    ];

    let plane_formats: Vec<ScanoutFormatModifier> = shared_mods
        .iter()
        .map(|&m| ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, m))
        .collect();
    let vulkan_mods: Vec<DrmFormatModifier> = shared_mods
        .iter()
        .map(|&m| DrmFormatModifier {
            fourcc: DRM_FORMAT_XRGB8888,
            modifier: m,
            sampleable: true,
            renderable: true,
        })
        .collect();

    let selected = negotiate_scanout_format(&plane_formats, &vulkan_mods, true);
    assert_eq!(
        selected,
        ScanoutFormatSelection {
            fourcc: Fourcc::Xrgb8888,
            modifiers: vec![
                Modifier::I915_x_tiled,
                Modifier::I915_y_tiled,
                Modifier::from(i915_4_tiled),
                Modifier::Linear,
            ],
            use_opaque: false,
        }
    );
}

#[test]
fn negotiate_scanout_format_prefers_non_ccs_fourcc_and_falls_back_when_only_ccs_exists() {
    let vk_mod = |fourcc, modifier| DrmFormatModifier {
        fourcc,
        modifier,
        sampleable: true,
        renderable: true,
    };

    // When the first preferred FourCC (Xrgb8888) only intersects on CCS while a later
    // preferred FourCC (Xbgr8888) has non-CCS overlap, prefer the non-CCS FourCC.
    let plane_mixed = vec![
        ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS),
        ScanoutFormatModifier::new(DRM_FORMAT_XBGR8888, u64::from(Modifier::I915_y_tiled)),
        ScanoutFormatModifier::new(DRM_FORMAT_XBGR8888, DRM_FORMAT_MOD_LINEAR),
    ];
    let vk_mixed = vec![
        vk_mod(DRM_FORMAT_XRGB8888, I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS),
        vk_mod(DRM_FORMAT_XBGR8888, u64::from(Modifier::I915_y_tiled)),
        vk_mod(DRM_FORMAT_XBGR8888, DRM_FORMAT_MOD_LINEAR),
    ];
    assert_eq!(
        negotiate_scanout_format(&plane_mixed, &vk_mixed, true),
        ScanoutFormatSelection {
            fourcc: Fourcc::Xbgr8888,
            modifiers: vec![Modifier::I915_y_tiled, Modifier::Linear],
            use_opaque: false,
        }
    );

    // Degenerate edge case: if every preferred FourCC ONLY shares Intel CCS modifiers, fall
    // back to the first preferred FourCC's CCS modifiers rather than leaving zero modifiers.
    let plane_ccs_only = vec![ScanoutFormatModifier::new(
        DRM_FORMAT_XRGB8888,
        I915_FORMAT_MOD_4_TILED_MTL_RC_CCS,
    )];
    let vk_ccs_only = vec![vk_mod(
        DRM_FORMAT_XRGB8888,
        I915_FORMAT_MOD_4_TILED_MTL_RC_CCS,
    )];
    assert_eq!(
        negotiate_scanout_format(&plane_ccs_only, &vk_ccs_only, true),
        ScanoutFormatSelection {
            fourcc: Fourcc::Xrgb8888,
            modifiers: vec![Modifier::from(I915_FORMAT_MOD_4_TILED_MTL_RC_CCS)],
            use_opaque: false,
        }
    );

    // Non-Intel vendor modifiers (AMD/NVIDIA) are preserved unchanged.
    let amd_tiled: u64 = 0x0200_0000_0000_0004;
    let nv_tiled = u64::from(Modifier::Nvidia_16bx2_block_four_gob);
    let plane_other_vendors = vec![
        ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, amd_tiled),
        ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, nv_tiled),
        ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
    ];
    let vk_other_vendors = vec![
        vk_mod(DRM_FORMAT_XRGB8888, amd_tiled),
        vk_mod(DRM_FORMAT_XRGB8888, nv_tiled),
        vk_mod(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
    ];
    assert_eq!(
        negotiate_scanout_format(&plane_other_vendors, &vk_other_vendors, true),
        ScanoutFormatSelection {
            fourcc: Fourcc::Xrgb8888,
            modifiers: vec![
                Modifier::from(amd_tiled),
                Modifier::Nvidia_16bx2_block_four_gob,
                Modifier::Linear,
            ],
            use_opaque: false,
        }
    );

    // Pipe-aligned AMD DCC without retile (GFX11) is ordered after displayable modifiers
    // and LINEAR, while retiled GFX11 DCC stays preferred.
    let amd_vendor = kylver_gpu::DRM_FORMAT_MOD_VENDOR_AMD << 56;
    let amd_pipe_only = amd_vendor | 4_u64 | (31 << 8) | (1 << 13) | (1 << 15);
    let amd_retiled = amd_vendor | 4_u64 | (31 << 8) | (1 << 13) | (1 << 14);
    let plane_amd = vec![
        ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, amd_pipe_only),
        ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
        ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, amd_retiled),
    ];
    let vk_amd = vec![
        vk_mod(DRM_FORMAT_XRGB8888, amd_pipe_only),
        vk_mod(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
        vk_mod(DRM_FORMAT_XRGB8888, amd_retiled),
    ];
    assert_eq!(
        negotiate_scanout_format(&plane_amd, &vk_amd, true).modifiers,
        vec![
            Modifier::from(amd_retiled),
            Modifier::Linear,
            Modifier::from(amd_pipe_only),
        ]
    );
}

#[test]
fn client_framebuffer_cache_evicts_by_unified_buffer_id_and_enforces_lru_cap() {
    let mut cache: ClientFramebufferCache<u32> = ClientFramebufferCache::new(3);
    assert!(cache.is_empty());

    cache.insert(ClientBufferId(10), None, 1001);
    cache.insert(ClientBufferId(20), None, 1002);
    cache.insert(ClientBufferId(30), None, 1003);
    assert_eq!(cache.len(), 3);

    // Touch entry 10 so entry 20 becomes LRU.
    assert_eq!(cache.get(ClientBufferId(10)), Some(&1001));

    // Inserting a 4th entry must evict LRU entry 20.
    cache.insert(ClientBufferId(40), None, 1004);
    assert_eq!(cache.len(), 3);
    assert_eq!(cache.get(ClientBufferId(20)), None);
    assert_eq!(cache.get(ClientBufferId(10)), Some(&1001));
    assert_eq!(cache.get(ClientBufferId(30)), Some(&1003));
    assert_eq!(cache.get(ClientBufferId(40)), Some(&1004));

    // Evicting by unified ClientBufferId removes matching entries cleanly.
    cache.evict(&[ClientBufferId(30), ClientBufferId(999)]);
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.get(ClientBufferId(10)), Some(&1001));
    assert_eq!(cache.get(ClientBufferId(30)), None);
    assert_eq!(cache.get(ClientBufferId(40)), Some(&1004));

    cache.evict(&[ClientBufferId(10)]);
    assert_eq!(cache.len(), 1);
    assert_eq!(cache.get(ClientBufferId(10)), None);
    assert_eq!(cache.get(ClientBufferId(40)), Some(&1004));

    cache.clear();
    assert!(cache.is_empty());
}

#[test]
fn select_free_dumb_slot_index_skips_active_and_pending_vblank_slots() {
    assert_eq!(select_free_dumb_slot_index(3, 0, Some(0), Some(1)), Some(2));
    assert_eq!(select_free_dumb_slot_index(3, 1, Some(1), Some(2)), Some(0));
    assert_eq!(select_free_dumb_slot_index(2, 0, Some(0), Some(1)), None);
    assert_eq!(select_free_dumb_slot_index(0, 0, None, None), None);
}
