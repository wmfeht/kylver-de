// SPDX-License-Identifier: MIT

//! DRM/GBM scanout format & modifier negotiation, plane capability queries, and dmabuf helpers.

use kylver_gpu::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ABGR2101010, DRM_FORMAT_ABGR16161616F, DRM_FORMAT_ARGB8888,
    DRM_FORMAT_ARGB2101010, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XBGR8888,
    DRM_FORMAT_XBGR2101010, DRM_FORMAT_XBGR16161616F, DRM_FORMAT_XRGB8888, DRM_FORMAT_XRGB2101010,
    DrmFormatModifier, DrmNodeId, ExportedDmabuf, OutputTransform, OverlayPlaneCaps,
    ScanoutFormatModifier, decode_amd_modifier, describe_drm_modifier,
};
use smithay::{
    backend::{
        allocator::{
            Fourcc, Modifier,
            dmabuf::{Dmabuf, DmabufFlags},
        },
        drm::{DrmNode, DrmSurface, PlaneInfo},
        renderer::utils::{Buffer as RendererBuffer, with_renderer_surface_state},
    },
    reexports::{
        drm::{
            Device as BasicDrmDevice, DriverCapability,
            control::{Device as ControlDevice, plane, property},
        },
        rustix::{
            fs::{major as dev_major, minor as dev_minor},
            io::fcntl_dupfd_cloexec,
        },
        wayland_server::protocol::{wl_buffer::WlBuffer, wl_surface::WlSurface},
    },
    wayland::compositor::{BufferAssignment, SurfaceAttributes, with_states},
};
use tracing::{debug, info, warn};

use super::{PREFERRED_HDR_SCANOUT_FOURCCS, PREFERRED_SCANOUT_FOURCCS};

/// Negotiated GBM swapchain pixel format and modifier list for a KMS primary plane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ScanoutFormatSelection {
    pub(super) fourcc: Fourcc,
    pub(super) modifiers: Vec<Modifier>,
    pub(super) use_opaque: bool,
}

pub(super) fn log_selected_scanout_config(
    connector: &str,
    hdr_enabled: bool,
    selection: &ScanoutFormatSelection,
) {
    let modifier_descs: Vec<String> = selection
        .modifiers
        .iter()
        .map(|&m| describe_drm_modifier(u64::from(m)))
        .collect();
    let amd_infos: Vec<_> = selection
        .modifiers
        .iter()
        .filter_map(|&m| decode_amd_modifier(u64::from(m)))
        .collect();
    let has_amd_dcc = amd_infos.iter().any(|i| i.dcc);
    if amd_infos
        .iter()
        .any(|i| i.is_pipe_aligned_non_displayable())
    {
        warn!(
            connector = %connector,
            fourcc = ?selection.fourcc,
            modifiers = ?modifier_descs,
            "selected scanout format includes pipe-aligned AMD DCC modifier without retile bit"
        );
    }
    info!(
        connector = %connector,
        fourcc = ?selection.fourcc,
        hdr_enabled,
        use_opaque = selection.use_opaque,
        has_amd_dcc,
        modifiers = ?modifier_descs,
        "negotiated DRM/GBM scanout swapchain format and modifiers"
    );
}

pub(super) fn smithay_dmabuf_from_exported(
    exported: &ExportedDmabuf,
    node: DrmNode,
) -> Option<Dmabuf> {
    let fourcc = Fourcc::try_from(exported.fourcc).ok()?;
    let modifier = Modifier::from(exported.modifier);
    let w = i32::try_from(exported.width).ok()?;
    let h = i32::try_from(exported.height).ok()?;
    if w <= 0 || h <= 0 {
        return None;
    }
    let dup_fd = fcntl_dupfd_cloexec(&exported.fd, 0).ok()?;
    let mut builder = Dmabuf::builder((w, h), fourcc, modifier, DmabufFlags::empty());
    builder.set_node(node);
    if !builder.add_plane(dup_fd, 0, exported.offset, exported.stride) {
        return None;
    }
    builder.build()
}

pub(super) fn extract_committed_wayland_buffer(
    surface: &WlSurface,
) -> Option<(WlBuffer, Option<RendererBuffer>)> {
    if let Some(Some(pair)) = with_renderer_surface_state(surface, |rs| {
        let held = rs.buffer()?.clone();
        let wl_buf: WlBuffer = (*held).clone();
        Some((wl_buf, Some(held)))
    }) {
        return Some(pair);
    }

    with_states(surface, |states| {
        let mut guard = states.cached_state.get::<SurfaceAttributes>();
        let attrs = guard.current();
        let BufferAssignment::NewBuffer(ref wl_buf) = *attrs.buffer.as_ref()? else {
            return None;
        };
        Some((wl_buf.clone(), None))
    })
}

pub(super) fn collect_primary_plane_formats(plane_info: &PlaneInfo) -> Vec<ScanoutFormatModifier> {
    plane_info
        .formats
        .iter()
        .map(|fmt| ScanoutFormatModifier::new(fmt.code as u32, u64::from(fmt.modifier)))
        .collect()
}

/// Returns `true` if `fourcc` carries an alpha channel suitable for KMS overlay blending.
const fn fourcc_has_alpha(fourcc: u32) -> bool {
    matches!(
        fourcc,
        DRM_FORMAT_ARGB8888 | DRM_FORMAT_ABGR8888 | DRM_FORMAT_ARGB2101010 | DRM_FORMAT_ABGR2101010
    )
}

fn format_supports_overlay_alpha(fmt: &ScanoutFormatModifier) -> bool {
    if fourcc_has_alpha(fmt.fourcc) {
        return true;
    }
    Fourcc::try_from(fmt.fourcc).is_ok_and(|code| {
        matches!(
            code,
            Fourcc::Argb8888
                | Fourcc::Abgr8888
                | Fourcc::Rgba8888
                | Fourcc::Bgra8888
                | Fourcc::Argb2101010
                | Fourcc::Abgr2101010
                | Fourcc::Rgba1010102
                | Fourcc::Bgra1010102
                | Fourcc::Argb16161616f
                | Fourcc::Abgr16161616f
        )
    })
}

/// Builds an [`OverlayPlaneCaps`] descriptor from a plane's index and supported DRM formats.
pub(super) fn build_overlay_plane_caps(
    plane_index: usize,
    formats: Vec<ScanoutFormatModifier>,
) -> OverlayPlaneCaps {
    let supports_alpha = formats.iter().any(format_supports_overlay_alpha);
    OverlayPlaneCaps {
        plane_index,
        formats,
        supports_alpha,
    }
}

/// Extracts hardware overlay plane handles and [`OverlayPlaneCaps`] from `DrmSurface::planes().overlay`.
pub(super) fn extract_overlay_planes(
    planes: &[PlaneInfo],
) -> (Vec<plane::Handle>, Vec<OverlayPlaneCaps>) {
    let mut handles = Vec::with_capacity(planes.len());
    let mut caps = Vec::with_capacity(planes.len());
    for (idx, plane_info) in planes.iter().enumerate() {
        let formats = collect_primary_plane_formats(plane_info);
        handles.push(plane_info.handle);
        caps.push(build_overlay_plane_caps(idx, formats));
    }
    (handles, caps)
}

pub(super) fn query_primary_plane_in_fence_support(drm_surface: &DrmSurface) -> bool {
    if drm_surface.is_legacy() {
        return false;
    }
    let has_syncobj_cap = drm_surface
        .get_driver_capability(DriverCapability::SyncObj)
        .is_ok_and(|val| val != 0);
    if !has_syncobj_cap {
        return false;
    }
    let Ok(props) = drm_surface.get_properties(drm_surface.plane()) else {
        return false;
    };
    let (prop_handles, _) = props.as_props_and_values();
    prop_handles.iter().any(|&handle| {
        drm_surface
            .get_property(handle)
            .ok()
            .and_then(|info| info.name().to_str().ok().map(str::to_owned))
            .is_some_and(|name| name == "IN_FENCE_FD")
    })
}

/// Probes whether `plane` exposes a mutable DRM `"rotation"` bitmask property for hardware KMS
/// plane rotation.
///
/// Legacy KMS surfaces and planes lacking a mutable `"rotation"` bitmask property return only
/// `[OutputTransform::Normal]` so callers fall back to pre-rotating in
/// [`crate::backend::scene::StageBSceneHost`] or
/// [`crate::cursor_theme::CursorSprite::transformed`] instead of triggering Smithay's
/// `Error::UnknownProperty`.
pub(super) fn query_plane_supported_transforms(
    drm_surface: &DrmSurface,
    plane: plane::Handle,
) -> Vec<OutputTransform> {
    if drm_surface.is_legacy() {
        return vec![OutputTransform::Normal];
    }
    let Ok(props) = drm_surface.get_properties(plane) else {
        return vec![OutputTransform::Normal];
    };
    let (prop_handles, _) = props.as_props_and_values();
    let has_rotation = prop_handles.iter().any(|&handle| {
        drm_surface.get_property(handle).ok().is_some_and(|info| {
            info.name().to_bytes() == b"rotation"
                && info.mutable()
                && matches!(info.value_type(), property::ValueType::Bitmask)
        })
    });
    if has_rotation {
        vec![
            OutputTransform::Normal,
            OutputTransform::Rotate90,
            OutputTransform::Rotate180,
            OutputTransform::Rotate270,
        ]
    } else {
        vec![OutputTransform::Normal]
    }
}

/// Extracts a Smithay-free [`DrmNodeId`] (`major`, `minor`) from a Smithay [`DrmNode`].
pub(super) fn drm_node_id_from_drm_node(node: DrmNode) -> DrmNodeId {
    DrmNodeId::new(i64::from(node.major()), i64::from(node.minor()))
}

/// Extracts a Smithay-free [`DrmNodeId`] (`major`, `minor`) from a raw Linux `dev_t` (`st_rdev`).
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "pure helper kept alongside drm_node_id_from_drm_node for rdev-based probing and unit tests"
    )
)]
pub(super) fn drm_node_id_from_rdev(dev_id: u64) -> DrmNodeId {
    DrmNodeId::new(i64::from(dev_major(dev_id)), i64::from(dev_minor(dev_id)))
}

/// Returns the opaque counterpart of an alpha DRM FourCC (e.g. `AR24 -> XR24`, `AB30 -> XB30`,
/// `AR30 -> XR30`, `AB4H -> XB4H`).
pub(super) const fn opaque_fourcc(fourcc: Fourcc) -> Fourcc {
    match fourcc {
        Fourcc::Argb8888 => Fourcc::Xrgb8888,
        Fourcc::Abgr8888 => Fourcc::Xbgr8888,
        Fourcc::Abgr2101010 => Fourcc::Xbgr2101010,
        Fourcc::Argb2101010 => Fourcc::Xrgb2101010,
        Fourcc::Abgr16161616f => Fourcc::Xbgr16161616f,
        other => other,
    }
}

/// Returns the pair of DRM FourCCs sharing the same underlying Vulkan format.
pub(super) const fn fourcc_family_codes(fourcc: Fourcc) -> [u32; 2] {
    match fourcc {
        Fourcc::Argb8888 | Fourcc::Xrgb8888 => [DRM_FORMAT_XRGB8888, DRM_FORMAT_ARGB8888],
        Fourcc::Abgr8888 | Fourcc::Xbgr8888 => [DRM_FORMAT_XBGR8888, DRM_FORMAT_ABGR8888],
        Fourcc::Abgr2101010 | Fourcc::Xbgr2101010 => {
            [DRM_FORMAT_XBGR2101010, DRM_FORMAT_ABGR2101010]
        }
        Fourcc::Argb2101010 | Fourcc::Xrgb2101010 => {
            [DRM_FORMAT_XRGB2101010, DRM_FORMAT_ARGB2101010]
        }
        Fourcc::Abgr16161616f | Fourcc::Xbgr16161616f => {
            [DRM_FORMAT_XBGR16161616F, DRM_FORMAT_ABGR16161616F]
        }
        other => [other as u32, other as u32],
    }
}

/// Linux DRM format modifier vendor prefix for Intel (`DRM_FORMAT_MOD_VENDOR_INTEL`).
const DRM_FORMAT_MOD_VENDOR_INTEL: u64 = 0x01;

/// Encodes an Intel DRM format modifier (`fourcc_mod_code(INTEL, val)` from `drm_fourcc.h`).
pub(super) const fn intel_drm_modifier(val: u64) -> u64 {
    (DRM_FORMAT_MOD_VENDOR_INTEL << 56) | (val & 0x00ff_ffff_ffff_ffff)
}

pub(super) const I915_FORMAT_MOD_Y_TILED_CCS: u64 = intel_drm_modifier(4);
pub(super) const I915_FORMAT_MOD_YF_TILED_CCS: u64 = intel_drm_modifier(5);
pub(super) const I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS: u64 = intel_drm_modifier(6);
pub(super) const I915_FORMAT_MOD_Y_TILED_GEN12_MC_CCS: u64 = intel_drm_modifier(7);
pub(super) const I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS_CC: u64 = intel_drm_modifier(8);
pub(super) const I915_FORMAT_MOD_4_TILED_DG2_RC_CCS: u64 = intel_drm_modifier(10);
pub(super) const I915_FORMAT_MOD_4_TILED_DG2_MC_CCS: u64 = intel_drm_modifier(11);
pub(super) const I915_FORMAT_MOD_4_TILED_DG2_RC_CCS_CC: u64 = intel_drm_modifier(12);
pub(super) const I915_FORMAT_MOD_4_TILED_MTL_RC_CCS: u64 = intel_drm_modifier(13);
pub(super) const I915_FORMAT_MOD_4_TILED_MTL_MC_CCS: u64 = intel_drm_modifier(14);
pub(super) const I915_FORMAT_MOD_4_TILED_MTL_RC_CCS_CC: u64 = intel_drm_modifier(15);
pub(super) const I915_FORMAT_MOD_4_TILED_LNL_CCS: u64 = intel_drm_modifier(16);
pub(super) const I915_FORMAT_MOD_4_TILED_BMG_CCS: u64 = intel_drm_modifier(17);

/// Returns `true` if `modifier` is an Intel i915/Xe Color Control Surface (CCS) compressed DRM
/// format modifier.
///
/// Intel CCS modifiers consume extra display-engine bandwidth and DDB blocks; allocating
/// compositor scanout swapchains with CCS can starve multi-monitor setups and leave a third
/// monitor black on Intel iGPUs (matching upstream niri `e261b641`).
///
/// `drm-fourcc 2.2.0` only defines named `Modifier` variants for `I915_y_tiled_ccs`,
/// `I915_y_tiled_gen12_rc_ccs`, and `I915_y_tiled_gen12_mc_ccs`, mapping newer Gen12+/DG2/MTL/
/// LNL/BMG CCS codes to `Modifier::Unrecognized(u64)`. Matching the canonical `drm_fourcc.h`
/// `u64` codes covers every Intel CCS modifier while preserving non-CCS Intel tiling modifiers
/// (`X_TILED`, `Y_TILED`, `Yf_TILED`, `4_TILED`), other vendors (AMD/NVIDIA/etc.), and `LINEAR`.
pub(super) const fn is_intel_ccs_modifier(modifier: u64) -> bool {
    matches!(
        modifier,
        I915_FORMAT_MOD_Y_TILED_CCS
            | I915_FORMAT_MOD_YF_TILED_CCS
            | I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS
            | I915_FORMAT_MOD_Y_TILED_GEN12_MC_CCS
            | I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS_CC
            | I915_FORMAT_MOD_4_TILED_DG2_RC_CCS
            | I915_FORMAT_MOD_4_TILED_DG2_MC_CCS
            | I915_FORMAT_MOD_4_TILED_DG2_RC_CCS_CC
            | I915_FORMAT_MOD_4_TILED_MTL_RC_CCS
            | I915_FORMAT_MOD_4_TILED_MTL_MC_CCS
            | I915_FORMAT_MOD_4_TILED_MTL_RC_CCS_CC
            | I915_FORMAT_MOD_4_TILED_LNL_CCS
            | I915_FORMAT_MOD_4_TILED_BMG_CCS
    )
}

/// Negotiates scanout format & modifiers for either SDR (`hdr_enabled == false`, falling back to
/// linear `XR24` on software rasterizers) or strict 10-bit PQ HDR (`hdr_enabled == true`,
/// requiring `supports_dmabuf_export` and returning `None` if no 10-bit PQ format overlaps — never
/// degrading HDR to 8-bit `XR24`).
pub(super) fn negotiate_scanout_format_for_hdr(
    primary_plane_formats: &[ScanoutFormatModifier],
    vulkan_modifiers: &[DrmFormatModifier],
    supports_dmabuf_export: bool,
    hdr_enabled: bool,
) -> Option<ScanoutFormatSelection> {
    if !hdr_enabled {
        return Some(negotiate_scanout_format(
            primary_plane_formats,
            vulkan_modifiers,
            supports_dmabuf_export,
        ));
    }
    if !supports_dmabuf_export {
        return None;
    }

    let mut ccs_only_fallback: Option<ScanoutFormatSelection> = None;
    for fourcc in PREFERRED_HDR_SCANOUT_FOURCCS {
        match match_fourcc_scanout_selection(fourcc, primary_plane_formats, vulkan_modifiers) {
            Some(FourccModifierMatch::NonCcs(selection)) => return Some(selection),
            Some(FourccModifierMatch::CcsOnly(selection)) => {
                let _ = ccs_only_fallback.get_or_insert(selection);
            }
            None => {}
        }
    }
    ccs_only_fallback
}

/// Pure DRM/GBM scanout swapchain format and modifier negotiation across KMS primary plane
/// capabilities and Vulkan renderable `(fourcc, modifier)` pairs.
///
/// Excludes Intel i915/Xe CCS compressed modifiers from the preferred scanout swapchain set so
/// multi-monitor Intel iGPU setups do not exhaust display-engine bandwidth; falls back to CCS
/// modifiers only in the degenerate case where no preferred FourCC shares any non-CCS modifier.
pub(super) fn negotiate_scanout_format(
    primary_plane_formats: &[ScanoutFormatModifier],
    vulkan_modifiers: &[DrmFormatModifier],
    supports_dmabuf_export: bool,
) -> ScanoutFormatSelection {
    if !supports_dmabuf_export {
        return negotiate_software_scanout_format(primary_plane_formats);
    }

    let mut ccs_only_fallback: Option<ScanoutFormatSelection> = None;
    for fourcc in PREFERRED_SCANOUT_FOURCCS {
        match match_fourcc_scanout_selection(fourcc, primary_plane_formats, vulkan_modifiers) {
            Some(FourccModifierMatch::NonCcs(selection)) => return selection,
            Some(FourccModifierMatch::CcsOnly(selection)) => {
                let _ = ccs_only_fallback.get_or_insert(selection);
            }
            None => {}
        }
    }

    if let Some(fallback) = ccs_only_fallback {
        debug!(
            fourcc = ?fallback.fourcc,
            modifier_count = fallback.modifiers.len(),
            "no non-CCS scanout modifier overlap found; falling back to Intel CCS modifiers"
        );
        return fallback;
    }

    default_linear_scanout_selection()
}

enum FourccModifierMatch {
    NonCcs(ScanoutFormatSelection),
    CcsOnly(ScanoutFormatSelection),
}

fn default_linear_scanout_selection() -> ScanoutFormatSelection {
    ScanoutFormatSelection {
        fourcc: Fourcc::Xrgb8888,
        modifiers: vec![Modifier::Linear, Modifier::Invalid],
        use_opaque: false,
    }
}

fn negotiate_software_scanout_format(
    primary_plane_formats: &[ScanoutFormatModifier],
) -> ScanoutFormatSelection {
    for fourcc in PREFERRED_SCANOUT_FOURCCS {
        let code = fourcc as u32;
        let opaque_code = opaque_fourcc(fourcc) as u32;
        let exact = primary_plane_formats.iter().any(|f| f.fourcc == code);
        let opaque_match = primary_plane_formats
            .iter()
            .any(|f| f.fourcc == opaque_code);
        if exact || opaque_match {
            return ScanoutFormatSelection {
                fourcc,
                modifiers: vec![Modifier::Linear, Modifier::Invalid],
                use_opaque: !exact,
            };
        }
    }
    default_linear_scanout_selection()
}

fn match_fourcc_scanout_selection(
    fourcc: Fourcc,
    primary_plane_formats: &[ScanoutFormatModifier],
    vulkan_modifiers: &[DrmFormatModifier],
) -> Option<FourccModifierMatch> {
    let code = fourcc as u32;
    let exact_plane_supported = primary_plane_formats.iter().any(|f| f.fourcc == code);
    let plane_mods = collect_plane_modifiers_for_fourcc(fourcc, primary_plane_formats);
    let vk_mods = collect_vulkan_renderable_modifiers_for_fourcc(fourcc, vulkan_modifiers);
    let mut intersected = intersect_plane_and_vulkan_modifiers(&plane_mods, &vk_mods);
    if intersected.is_empty() {
        return None;
    }

    let mut non_ccs: Vec<u64> = intersected
        .iter()
        .copied()
        .filter(|&m| !is_intel_ccs_modifier(m))
        .collect();

    if non_ccs.is_empty() {
        sort_modifiers_preferred_first(&mut intersected);
        return Some(FourccModifierMatch::CcsOnly(ScanoutFormatSelection {
            fourcc,
            modifiers: intersected.into_iter().map(Modifier::from).collect(),
            use_opaque: !exact_plane_supported,
        }));
    }

    sort_modifiers_preferred_first(&mut non_ccs);
    Some(FourccModifierMatch::NonCcs(ScanoutFormatSelection {
        fourcc,
        modifiers: non_ccs.into_iter().map(Modifier::from).collect(),
        use_opaque: !exact_plane_supported,
    }))
}

fn collect_plane_modifiers_for_fourcc(
    fourcc: Fourcc,
    primary_plane_formats: &[ScanoutFormatModifier],
) -> Vec<u64> {
    let code = fourcc as u32;
    let opaque_code = opaque_fourcc(fourcc) as u32;
    let mut mods = Vec::new();
    for f in primary_plane_formats {
        let matches_fourcc = f.fourcc == code || f.fourcc == opaque_code;
        if matches_fourcc && !mods.contains(&f.modifier) {
            mods.push(f.modifier);
        }
    }
    mods
}

fn collect_vulkan_renderable_modifiers_for_fourcc(
    fourcc: Fourcc,
    vulkan_modifiers: &[DrmFormatModifier],
) -> Vec<u64> {
    let family = fourcc_family_codes(fourcc);
    let mut mods = Vec::new();
    for f in vulkan_modifiers {
        let matches_renderable = f.renderable && family.contains(&f.fourcc);
        if matches_renderable && !mods.contains(&f.modifier) {
            mods.push(f.modifier);
        }
    }
    // `XR30`/`AR30` require Vulkan `MUTABLE_FORMAT` views between `A2R10G10B10_UNORM_PACK32` and
    // `A2B10G10R10_UNORM_PACK32`, so both formats must report `COLOR_ATTACHMENT` for each modifier.
    if matches!(fourcc, Fourcc::Xrgb2101010 | Fourcc::Argb2101010) {
        let ab30_family = [DRM_FORMAT_XBGR2101010, DRM_FORMAT_ABGR2101010];
        mods.retain(|modifier| {
            vulkan_modifiers
                .iter()
                .any(|f| f.renderable && ab30_family.contains(&f.fourcc) && f.modifier == *modifier)
        });
    }
    mods
}

fn intersect_plane_and_vulkan_modifiers(plane_mods: &[u64], vk_mods: &[u64]) -> Vec<u64> {
    if plane_mods.is_empty() || vk_mods.is_empty() {
        return Vec::new();
    }
    let mut intersected: Vec<u64> = plane_mods
        .iter()
        .copied()
        .filter(|m| vk_mods.contains(m))
        .collect();

    // Special case matching Smithay's GbmBufferedSurface: if one side only exposes implicit
    // `DRM_FORMAT_MOD_INVALID` and the other supports explicit `DRM_FORMAT_MOD_LINEAR`, allow
    // implicit GBM allocation.
    if intersected.is_empty() && allows_implicit_linear_fallback(plane_mods, vk_mods) {
        intersected.push(DRM_FORMAT_MOD_INVALID);
    }
    intersected
}

fn allows_implicit_linear_fallback(plane_mods: &[u64], vk_mods: &[u64]) -> bool {
    let plane_only_invalid = plane_mods == [DRM_FORMAT_MOD_INVALID];
    let vk_only_invalid = vk_mods == [DRM_FORMAT_MOD_INVALID];
    let vk_has_linear = vk_mods.contains(&DRM_FORMAT_MOD_LINEAR);
    let plane_has_linear = plane_mods.contains(&DRM_FORMAT_MOD_LINEAR);
    (plane_only_invalid && vk_has_linear) || (vk_only_invalid && plane_has_linear)
}

fn sort_modifiers_preferred_first(mods: &mut [u64]) {
    // Order explicit displayable non-CCS modifiers first, LINEAR second, non-displayable
    // pipe-aligned AMD DCC third, and INVALID last.
    mods.sort_by_cached_key(|&m| match m {
        DRM_FORMAT_MOD_INVALID => 3_u8,
        DRM_FORMAT_MOD_LINEAR => 1_u8,
        other
            if decode_amd_modifier(other).is_some_and(|i| i.is_pipe_aligned_non_displayable()) =>
        {
            debug!(
                modifier_desc = %describe_drm_modifier(other),
                "deprioritizing pipe-aligned AMD DCC modifier without retile bit"
            );
            2_u8
        }
        _ => 0_u8,
    });
}
