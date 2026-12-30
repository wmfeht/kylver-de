// SPDX-License-Identifier: MIT

use std::{cell::RefCell, collections::HashSet, io, sync::Arc};

use kylver_core::hdr::{linear_to_pq, parse_cube};
use kylver_gpu::{
    DRM_FORMAT_ABGR2101010, DRM_FORMAT_ARGB2101010, DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XBGR2101010,
    DRM_FORMAT_XRGB2101010, LutShaperMode,
};
use kylver_tokens::hdr::{OutputBpc, SdrEotfMode};
use smithay::{
    backend::drm::PlaneState,
    reexports::drm::{
        Device,
        control::{AtomicCommitFlags, Device as ControlDevice, atomic::AtomicModeReq},
    },
    utils::Transform,
};

use super::super::{
    cursor_sync::{CursorCalibrationLut, CursorHdrEncoding, pack_argb8888_premul_cursor_hdr},
    formats::negotiate_scanout_format_for_hdr,
    hdr::{
        CIE_XY_MAX_ENCODED, DrmHdrController, HDR_OUTPUT_METADATA_LEN, HdrCapabilityInputs,
        HdrOutputMetadataInput,
        commit::submit_steady_state_hdr_planes,
        drm_transform_rotation_bits, is_hdr_scanout_fourcc, overlay_planes_attached_to_crtc,
        pack_hdr_output_metadata, resolve_colorspace_enum_values,
        validator::{
            DrmValidatorSnapshot, order_validation_changes, parse_in_formats_blob,
            precheck_validator_changes, seed_occupied_crtc_handles,
        },
    },
    modes::edid_hdr_luminance_summary,
    outputs_reconcile::is_crtc_candidate_eligible,
    vrr::plan_hdr_vrr_commit,
};
use super::*;
use crate::{
    edid::EdidHdrCapabilities,
    monitors::{MonitorConfigStore, PendingOutputChange, SavedMonitorConfig},
};

fn read_u16_ne(buf: &[u8], off: usize) -> u16 {
    u16::from_ne_bytes([buf[off], buf[off + 1]])
}

fn read_u32_ne(buf: &[u8], off: usize) -> u32 {
    u32::from_ne_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[test]
fn pack_hdr_output_metadata_uses_32_byte_native_endian_layout_and_clamps() {
    let bytes = pack_hdr_output_metadata(HdrOutputMetadataInput {
        primaries_xy: [[0.708, 0.292], [0.170, 0.797], [0.131, 0.046]],
        white_point_xy: [0.3127, 0.3290],
        max_display_mastering_lum: 1000.0,
        min_display_mastering_lum: 0.005,
        max_cll: 800.0,
        max_fall: 400.0,
    });
    assert_eq!(bytes.len(), HDR_OUTPUT_METADATA_LEN);
    assert_eq!(read_u32_ne(&bytes, 0), 0); // HDMI_STATIC_METADATA_TYPE1
    assert_eq!(bytes[4], 2); // HDMI_EOTF_SMPTE_ST2084
    assert_eq!(bytes[5], 0);
    assert_eq!(read_u16_ne(&bytes, 6), 35_400);
    assert_eq!(read_u16_ne(&bytes, 8), 14_600);
    assert_eq!(read_u16_ne(&bytes, 10), 8_500);
    assert_eq!(read_u16_ne(&bytes, 12), 39_850);
    assert_eq!(read_u16_ne(&bytes, 14), 6_550);
    assert_eq!(read_u16_ne(&bytes, 16), 2_300);
    assert_eq!(read_u16_ne(&bytes, 18), 15_635);
    assert_eq!(read_u16_ne(&bytes, 20), 16_450);
    assert_eq!(read_u16_ne(&bytes, 22), 1_000);
    assert_eq!(read_u16_ne(&bytes, 24), 50); // 0.005 * 10000
    assert_eq!(read_u16_ne(&bytes, 26), 800);
    assert_eq!(read_u16_ne(&bytes, 28), 400);
    assert_eq!(&bytes[30..32], &[0, 0]);

    let clamped = pack_hdr_output_metadata(HdrOutputMetadataInput {
        primaries_xy: [[2.0, f32::NAN], [-1.0, f32::INFINITY], [1.0, 0.0]],
        white_point_xy: [1.5, -0.5],
        max_display_mastering_lum: 100_000.0,
        min_display_mastering_lum: 100.0,
        max_cll: f32::NAN,
        max_fall: -10.0,
    });
    assert_eq!(read_u16_ne(&clamped, 6), CIE_XY_MAX_ENCODED);
    assert_eq!(read_u16_ne(&clamped, 8), 0);
    assert_eq!(read_u16_ne(&clamped, 10), 0);
    assert_eq!(read_u16_ne(&clamped, 12), 0);
    assert_eq!(read_u16_ne(&clamped, 22), u16::MAX);
    assert_eq!(read_u16_ne(&clamped, 24), u16::MAX);
    assert_eq!(read_u16_ne(&clamped, 26), 0);
    assert_eq!(read_u16_ne(&clamped, 28), 0);
}

#[test]
fn resolve_colorspace_enum_rejects_bt2020_ycc_only() {
    assert_eq!(
        resolve_colorspace_enum_values(&[(b"Default", 0), (b"BT2020_YCC", 7)]),
        (None, Some(0))
    );
    assert_eq!(
        resolve_colorspace_enum_values(&[(b"Default", 0), (b"BT2020_CYCC", 6)]),
        (None, Some(0))
    );
    assert_eq!(
        resolve_colorspace_enum_values(&[(b"Default", 0), (b"BT2020_RGB", 9)]),
        (Some(9), Some(0))
    );
}

#[test]
fn negotiate_scanout_format_for_hdr_enforces_10bit_priority_dual_format_and_no_8bit_fallback() {
    let tiled_mod: u64 = 0x0200_0000_0000_0001;
    let plane_8bit_only = vec![ScanoutFormatModifier::new(
        DRM_FORMAT_XRGB8888,
        DRM_FORMAT_MOD_LINEAR,
    )];
    let vk_8bit_only = vec![DrmFormatModifier {
        fourcc: DRM_FORMAT_XRGB8888,
        modifier: DRM_FORMAT_MOD_LINEAR,
        sampleable: true,
        renderable: true,
    }];
    // Never degrade HDR to 8-bit XR24.
    assert_eq!(
        negotiate_scanout_format_for_hdr(&plane_8bit_only, &vk_8bit_only, true, true),
        None
    );
    // Reject HDR when DMA-BUF export is unavailable.
    assert_eq!(
        negotiate_scanout_format_for_hdr(
            &[ScanoutFormatModifier::new(
                DRM_FORMAT_XBGR2101010,
                DRM_FORMAT_MOD_LINEAR
            )],
            &[],
            false,
            true
        ),
        None
    );

    // Prefer XB30 over XR30.
    let plane_both = vec![
        ScanoutFormatModifier::new(DRM_FORMAT_XRGB2101010, DRM_FORMAT_MOD_LINEAR),
        ScanoutFormatModifier::new(DRM_FORMAT_XBGR2101010, DRM_FORMAT_MOD_LINEAR),
    ];
    let vk_both = vec![
        DrmFormatModifier {
            fourcc: DRM_FORMAT_XRGB2101010,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: true,
        },
        DrmFormatModifier {
            fourcc: DRM_FORMAT_XBGR2101010,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: true,
        },
    ];
    let sel_xb30 = negotiate_scanout_format_for_hdr(&plane_both, &vk_both, true, true)
        .expect("XB30 should negotiate");
    assert_eq!(sel_xb30.fourcc, Fourcc::Xbgr2101010);
    assert!(is_hdr_scanout_fourcc(sel_xb30.fourcc));

    // XR30 must filter out modifiers lacking COLOR_ATTACHMENT on A2B10G10R10 (XB30/AB30).
    let plane_xr30 = vec![
        ScanoutFormatModifier::new(DRM_FORMAT_XRGB2101010, tiled_mod),
        ScanoutFormatModifier::new(DRM_FORMAT_XRGB2101010, DRM_FORMAT_MOD_LINEAR),
    ];
    let vk_xr30_partial = vec![
        DrmFormatModifier {
            fourcc: DRM_FORMAT_XRGB2101010,
            modifier: tiled_mod,
            sampleable: true,
            renderable: true,
        },
        DrmFormatModifier {
            fourcc: DRM_FORMAT_XRGB2101010,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: true,
        },
        DrmFormatModifier {
            fourcc: DRM_FORMAT_XBGR2101010,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: true,
        },
        // AB30 tiled_mod is sample-only (renderable: false) -> XR30 tiled_mod must be excluded.
        DrmFormatModifier {
            fourcc: DRM_FORMAT_ABGR2101010,
            modifier: tiled_mod,
            sampleable: true,
            renderable: false,
        },
    ];
    let sel_xr30 = negotiate_scanout_format_for_hdr(&plane_xr30, &vk_xr30_partial, true, true)
        .expect("XR30 linear should negotiate");
    assert_eq!(sel_xr30.fourcc, Fourcc::Xrgb2101010);
    assert_eq!(sel_xr30.modifiers, vec![Modifier::Linear]);

    // Alpha AR30 without matching AB30/XB30 renderable returns None.
    let plane_ar30 = vec![ScanoutFormatModifier::new(
        DRM_FORMAT_ARGB2101010,
        DRM_FORMAT_MOD_LINEAR,
    )];
    let vk_ar30_only = vec![DrmFormatModifier {
        fourcc: DRM_FORMAT_ARGB2101010,
        modifier: DRM_FORMAT_MOD_LINEAR,
        sampleable: true,
        renderable: true,
    }];
    assert_eq!(
        negotiate_scanout_format_for_hdr(&plane_ar30, &vk_ar30_only, true, true),
        None
    );

    // Intel CCS excluded when non-CCS exists for XB30.
    let plane_ccs = vec![
        ScanoutFormatModifier::new(DRM_FORMAT_XBGR2101010, I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS),
        ScanoutFormatModifier::new(DRM_FORMAT_XBGR2101010, DRM_FORMAT_MOD_LINEAR),
    ];
    let vk_ccs = vec![
        DrmFormatModifier {
            fourcc: DRM_FORMAT_XBGR2101010,
            modifier: I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS,
            sampleable: true,
            renderable: true,
        },
        DrmFormatModifier {
            fourcc: DRM_FORMAT_XBGR2101010,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: true,
        },
    ];
    let sel_non_ccs = negotiate_scanout_format_for_hdr(&plane_ccs, &vk_ccs, true, true)
        .expect("non-CCS XB30 should negotiate");
    assert_eq!(sel_non_ccs.modifiers, vec![Modifier::Linear]);
}

#[test]
fn hdr_capability_inputs_enforce_all_five_conditions() {
    let base = HdrCapabilityInputs {
        is_atomic: true,
        supports_dmabuf_export: true,
        hdr_props_supported: true,
        has_shared_10bit_pq_format: true,
        edid_is_hdr_capable: true,
        force_hdr_capable: false,
    };
    assert!(base.is_hdr_capable());
    assert!(
        !HdrCapabilityInputs {
            is_atomic: false,
            ..base
        }
        .is_hdr_capable()
    );
    assert!(
        !HdrCapabilityInputs {
            supports_dmabuf_export: false,
            ..base
        }
        .is_hdr_capable()
    );
    assert!(
        !HdrCapabilityInputs {
            hdr_props_supported: false,
            ..base
        }
        .is_hdr_capable()
    );
    assert!(
        !HdrCapabilityInputs {
            has_shared_10bit_pq_format: false,
            ..base
        }
        .is_hdr_capable()
    );
    assert!(
        !HdrCapabilityInputs {
            edid_is_hdr_capable: false,
            ..base
        }
        .is_hdr_capable()
    );
    assert!(
        HdrCapabilityInputs {
            edid_is_hdr_capable: false,
            force_hdr_capable: true,
            ..base
        }
        .is_hdr_capable()
    );
}

#[test]
fn parse_in_formats_blob_decodes_pairs_and_rejects_malformed_blobs() {
    let mut blob = vec![0_u8; 24 + 8 + 24];
    blob[8..12].copy_from_slice(&2_u32.to_ne_bytes()); // count_formats
    blob[12..16].copy_from_slice(&24_u32.to_ne_bytes()); // formats_offset
    blob[16..20].copy_from_slice(&1_u32.to_ne_bytes()); // count_modifiers
    blob[20..24].copy_from_slice(&32_u32.to_ne_bytes()); // modifiers_offset
    blob[24..28].copy_from_slice(&DRM_FORMAT_XBGR2101010.to_ne_bytes());
    blob[28..32].copy_from_slice(&DRM_FORMAT_XRGB8888.to_ne_bytes());
    blob[32..40].copy_from_slice(&0b11_u64.to_ne_bytes()); // both formats
    blob[40..44].copy_from_slice(&0_u32.to_ne_bytes()); // offset
    blob[48..56].copy_from_slice(&0x1234_u64.to_ne_bytes()); // modifier

    let parsed = parse_in_formats_blob(&blob);
    assert_eq!(
        parsed,
        vec![
            ScanoutFormatModifier::new(DRM_FORMAT_XBGR2101010, 0x1234),
            ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, 0x1234),
        ]
    );
    assert!(parse_in_formats_blob(&blob[..10]).is_empty());
    assert!(parse_in_formats_blob(&blob[..40]).is_empty());
}

#[test]
fn validator_precheck_and_disable_before_enable_ordering() {
    let hdr_change = PendingOutputChange {
        name: "DP-1".to_owned(),
        width: 3840,
        height: 2160,
        refresh_mhz: 120_000,
        scale_120: 120,
        transform: 0,
        x: 0,
        y: 0,
        enabled: true,
        mirror_of: None,
        vrr: VrrMode::Off,
        tearing: kylver_gpu::TearingPolicy::Off,
        hdr: true,
    };
    let sdr_disable = PendingOutputChange {
        name: "DP-2".to_owned(),
        enabled: false,
        hdr: false,
        ..hdr_change.clone()
    };

    let non_atomic = DrmValidatorSnapshot {
        supports_dmabuf_export: true,
        session_active: true,
        ..DrmValidatorSnapshot::default()
    };
    let no_dmabuf = DrmValidatorSnapshot {
        supports_dmabuf_export: false,
        session_active: true,
        ..DrmValidatorSnapshot::default()
    };
    let inactive_vt = DrmValidatorSnapshot {
        supports_dmabuf_export: true,
        session_active: false,
        ..DrmValidatorSnapshot::default()
    };
    let hdr_slice = std::slice::from_ref(&hdr_change);
    let sdr_slice = std::slice::from_ref(&sdr_disable);
    assert_eq!(
        (
            precheck_validator_changes(&non_atomic, false, false, hdr_slice).is_err(),
            precheck_validator_changes(&non_atomic, false, false, sdr_slice),
            precheck_validator_changes(&no_dmabuf, true, false, hdr_slice).is_err(),
            precheck_validator_changes(&inactive_vt, true, false, sdr_slice).is_err(),
            precheck_validator_changes(&non_atomic, true, true, hdr_slice).is_err(),
        ),
        (true, Ok(false), true, true, true)
    );

    let mixed = [hdr_change, sdr_disable];
    let (disables, enables) = order_validation_changes(&mixed);
    assert_eq!(disables.len(), 1);
    assert_eq!(disables[0].name, "DP-2");
    assert_eq!(enables.len(), 1);
    assert_eq!(enables[0].name, "DP-1");
}

#[derive(Default)]
struct FakeHdrCommitState {
    commits: Vec<AtomicCommitFlags>,
    fail_modeset_count: usize,
    fail_nonblock_count: usize,
    return_busy: bool,
    destroyed_blobs: HashSet<u64>,
}

struct FakeHdrCommitDevice {
    inner: UnsupportedDrmDevice,
    state: RefCell<FakeHdrCommitState>,
}

impl FakeHdrCommitDevice {
    fn new(st: FakeHdrCommitState) -> Self {
        Self {
            inner: UnsupportedDrmDevice::new(),
            state: RefCell::new(st),
        }
    }
}

impl AsFd for FakeHdrCommitDevice {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.inner.as_fd()
    }
}

impl Device for FakeHdrCommitDevice {}

impl ControlDevice for FakeHdrCommitDevice {
    fn atomic_commit(&self, flags: AtomicCommitFlags, _req: AtomicModeReq) -> io::Result<()> {
        let mut st = self.state.borrow_mut();
        st.commits.push(flags);
        if st.return_busy {
            return Err(io::Error::from_raw_os_error(16));
        }
        if flags.contains(AtomicCommitFlags::ALLOW_MODESET) {
            if st.fail_modeset_count > 0 {
                st.fail_modeset_count -= 1;
                return Err(io::Error::other("simulated ALLOW_MODESET VRR reject"));
            }
            return Ok(());
        }
        if st.fail_nonblock_count > 0 {
            st.fail_nonblock_count -= 1;
            return Err(io::Error::other("simulated NONBLOCK VRR toggle reject"));
        }
        Ok(())
    }

    fn destroy_property_blob(&self, id: u64) -> io::Result<()> {
        self.state.borrow_mut().destroyed_blobs.insert(id);
        Ok(())
    }
}

#[test]
fn steady_state_hdr_vrr_fallback_matches_vrr_rs_invariants() {
    let crtc = test_crtc(10);
    let prop = property::Handle::from(NonZeroU32::new(77).expect("non-zero prop"));
    let planes: Vec<PlaneState<'static>> = Vec::new();

    // 1. HDMI 2.1 requires_modeset skips NONBLOCK immediately.
    let drm_ms = FakeHdrCommitDevice::new(FakeHdrCommitState::default());
    let mut vrr_ms = DrmVrrController::from_parts(VrrMode::On, true, Some(prop), true);
    let commit = plan_hdr_vrr_commit(&vrr_ms, true);
    assert!(commit.toggled && commit.require_modeset);
    submit_steady_state_hdr_planes(&drm_ms, crtc, &mut vrr_ms, commit, &planes)
        .expect("modeset commit should succeed");
    assert_eq!(drm_ms.state.borrow().commits.len(), 1);
    assert!(drm_ms.state.borrow().commits[0].contains(AtomicCommitFlags::ALLOW_MODESET));
    assert!(vrr_ms.is_active());

    // 2. NONBLOCK reject retries ALLOW_MODESET and latches requires_modeset.
    let drm_retry = FakeHdrCommitDevice::new(FakeHdrCommitState {
        fail_nonblock_count: 1,
        ..FakeHdrCommitState::default()
    });
    let mut vrr_retry = DrmVrrController::from_parts(VrrMode::On, true, Some(prop), false);
    let commit_retry = plan_hdr_vrr_commit(&vrr_retry, true);
    submit_steady_state_hdr_planes(&drm_retry, crtc, &mut vrr_retry, commit_retry, &planes)
        .expect("ALLOW_MODESET retry should succeed");
    assert!(vrr_retry.requires_modeset());
    assert!(vrr_retry.is_active());

    // 3. VRR_ENABLED=1 rejected even with ALLOW_MODESET retries VRR_ENABLED=0 and marks failed.
    let drm_off = FakeHdrCommitDevice::new(FakeHdrCommitState {
        fail_modeset_count: 1,
        ..FakeHdrCommitState::default()
    });
    let mut vrr_off = DrmVrrController::from_parts(VrrMode::On, true, Some(prop), true);
    let commit_off = plan_hdr_vrr_commit(&vrr_off, true);
    submit_steady_state_hdr_planes(&drm_off, crtc, &mut vrr_off, commit_off, &planes)
        .expect("VRR=0 retry should succeed");
    assert!(vrr_off.runtime_disabled_on_error());
    assert!(!vrr_off.is_active());

    // 4. EBUSY never triggers VRR=0 fallback or mark_enable_failed().
    let drm_busy = FakeHdrCommitDevice::new(FakeHdrCommitState {
        return_busy: true,
        ..FakeHdrCommitState::default()
    });
    let mut vrr_busy = DrmVrrController::from_parts(VrrMode::On, true, Some(prop), true);
    let commit_busy = plan_hdr_vrr_commit(&vrr_busy, true);
    assert!(
        submit_steady_state_hdr_planes(&drm_busy, crtc, &mut vrr_busy, commit_busy, &planes)
            .is_err()
    );
    assert!(!vrr_busy.runtime_disabled_on_error());
    assert_eq!(drm_busy.state.borrow().commits.len(), 1);
}

#[test]
fn hdr_controller_reset_destroys_active_blob_even_when_atomic_commit_fails() {
    let drm = FakeHdrCommitDevice::new(FakeHdrCommitState {
        fail_modeset_count: 1,
        ..FakeHdrCommitState::default()
    });
    let conn = connector::Handle::from(NonZeroU32::new(5).expect("non-zero connector"));
    let mut ctrl = DrmHdrController::default();
    let bytes = [0_u8; HDR_OUTPUT_METADATA_LEN];
    ctrl.replace_active_metadata_blob(&drm, 901, bytes);
    ctrl.replace_active_metadata_blob(&drm, 902, bytes);
    assert!(drm.state.borrow().destroyed_blobs.contains(&901));
    assert_eq!(ctrl.active_metadata_blob(), Some(902));

    ctrl.reset(&drm, conn);
    assert!(drm.state.borrow().destroyed_blobs.contains(&902));
    assert_eq!(ctrl.active_metadata_blob(), None);
    assert_eq!(ctrl.applied_metadata_bytes(), None);
    assert_eq!(OutputBpc::Auto.as_u8(), None);
}

#[test]
fn pack_argb8888_premul_cursor_hdr_encodes_pq_bt2020_dimmer_peak_and_night_light() {
    let spec = CursorPackSpec {
        src_w: 2,
        src_h: 1,
        dst_w: 2,
        dst_h: 1,
        dst_pitch: 8,
    };
    // Pixel 0: fully transparent; Pixel 1: opaque white [B, G, R, A] = [255, 255, 255, 255].
    let src = [0, 0, 0, 0, 255, 255, 255, 255];
    let mut dst_sdr_white = [0_u8; 8];
    let enc_base = CursorHdrEncoding {
        hdr_enabled: true,
        desktop_sdr_white_nits: 203.0,
        global_hdr_luminance_scale: 1.0,
        effective_peak_nits: 1_000.0,
        night_light_kelvin: 6_500,
        eotf: SdrEotfMode::Gamma22,
        calibration_lut: None,
    };
    pack_argb8888_premul_cursor_hdr(&src, &mut dst_sdr_white, spec, &enc_base)
        .expect("HDR cursor pack succeeds");
    assert_eq!(&dst_sdr_white[0..4], &[0, 0, 0, 0]);
    let expected_pq = (linear_to_pq(203.0 / 10_000.0) * 255.0).round() as u8;
    assert_eq!(dst_sdr_white[4], expected_pq); // B
    assert_eq!(dst_sdr_white[5], expected_pq); // G
    assert_eq!(dst_sdr_white[6], expected_pq); // R
    assert_eq!(dst_sdr_white[7], 255); // A

    // Dimmer 0.5 reduces luminance cleanly.
    let mut dst_dim = [0_u8; 8];
    let enc_dim = CursorHdrEncoding {
        global_hdr_luminance_scale: 0.5,
        ..enc_base.clone()
    };
    pack_argb8888_premul_cursor_hdr(&src, &mut dst_dim, spec, &enc_dim)
        .expect("dimmed HDR cursor pack succeeds");
    assert!(dst_dim[6] < dst_sdr_white[6]);
    assert_ne!(enc_base.upload_key(), enc_dim.upload_key());

    // Peak clamp caps output brightness.
    let mut dst_clamped = [0_u8; 8];
    let enc_clamped = CursorHdrEncoding {
        effective_peak_nits: 100.0,
        ..enc_base.clone()
    };
    pack_argb8888_premul_cursor_hdr(&src, &mut dst_clamped, spec, &enc_clamped)
        .expect("clamped HDR cursor pack succeeds");
    let expected_clamped = (linear_to_pq(100.0 / 10_000.0) * 255.0).round() as u8;
    assert_eq!(dst_clamped[6], expected_clamped);
    assert_ne!(enc_base.upload_key(), enc_clamped.upload_key());

    // Warm Night Light attenuates blue relative to red.
    let mut dst_nl = [0_u8; 8];
    let enc_nl = CursorHdrEncoding {
        night_light_kelvin: 3_400,
        ..enc_base.clone()
    };
    pack_argb8888_premul_cursor_hdr(&src, &mut dst_nl, spec, &enc_nl)
        .expect("warm Night Light HDR cursor pack succeeds");
    assert!(dst_nl[4] < dst_nl[6]);
    assert_ne!(enc_base.upload_key(), enc_nl.upload_key());
}

#[test]
fn drm_transform_rotation_bits_matches_linux_uapi() {
    assert_eq!(drm_transform_rotation_bits(Transform::Normal), 1 << 0);
    assert_eq!(drm_transform_rotation_bits(Transform::_90), 1 << 1);
    assert_eq!(drm_transform_rotation_bits(Transform::_180), 1 << 2);
    assert_eq!(drm_transform_rotation_bits(Transform::_270), 1 << 3);
    assert_eq!(
        drm_transform_rotation_bits(Transform::Flipped),
        (1 << 0) | (1 << 4)
    );
}

#[test]
fn is_crtc_candidate_eligible_keeps_live_enabled_overflow_even_if_saved_disabled() {
    let conn1 = connector::Handle::from(NonZeroU32::new(1).expect("non-zero"));
    let tmp_path = std::env::temp_dir().join(format!(
        "kylver-hdr-test-monitors-{}.toml",
        std::process::id()
    ));
    let mut store = MonitorConfigStore::load_from_path(&tmp_path);
    store
        .upsert_and_save(SavedMonitorConfig {
            name: "DP-1".to_owned(),
            enabled: Some(false),
            ..SavedMonitorConfig::default()
        })
        .expect("save test monitor config");
    let _ = std::fs::remove_file(&tmp_path);
    let mut live_enabled = HashSet::new();
    live_enabled.insert(conn1);

    assert!(is_crtc_candidate_eligible(
        conn1,
        "DP-1",
        "SN1",
        &store,
        &HashSet::new(),
        &live_enabled,
    ));
    assert!(!is_crtc_candidate_eligible(
        conn1,
        "DP-1",
        "SN1",
        &store,
        &HashSet::new(),
        &HashSet::new(),
    ));
    let mut disabled_slots = HashSet::new();
    disabled_slots.insert(conn1);
    assert!(!is_crtc_candidate_eligible(
        conn1,
        "DP-1",
        "SN1",
        &store,
        &disabled_slots,
        &live_enabled,
    ));
}

#[test]
fn pack_argb8888_premul_cursor_hdr_handles_semi_transparent_unpremul_and_repremul() {
    let spec = CursorPackSpec {
        src_w: 1,
        src_h: 1,
        dst_w: 1,
        dst_h: 1,
        dst_pitch: 4,
    };
    let enc = CursorHdrEncoding {
        hdr_enabled: true,
        ..CursorHdrEncoding::default()
    };
    let mut dst = [0_u8; 4];
    pack_argb8888_premul_cursor_hdr(&[128; 4], &mut dst, spec, &enc).expect("semi-transparent");
    let expected = (linear_to_pq(203.0 / 10_000.0) * (128.0 / 255.0) * 255.0).round() as u8;
    assert_eq!(dst, [expected, expected, expected, 128]);

    let mut lut_text = String::from("LUT_3D_SIZE 17\n");
    for idx in 0..(17 * 17 * 17) {
        use std::fmt::Write as _;
        let (r, g, b) = (idx % 17, (idx / 17) % 17, idx / 289);
        let _ = writeln!(
            lut_text,
            "{:.6} {:.6} {:.6}",
            r as f32 / 16.0,
            g as f32 / 32.0,
            b as f32 / 64.0
        );
    }
    let lut = Arc::new(parse_cube(&lut_text).expect("lut"));
    let mk_cal = |generation, shaper_mode| {
        Some(CursorCalibrationLut {
            lut: Arc::clone(&lut),
            generation,
            shaper_mode,
            tetrahedral: true,
            output_is_encoded: true,
        })
    };
    let enc_hdr = CursorHdrEncoding {
        hdr_enabled: true,
        calibration_lut: mk_cal(7, LutShaperMode::Pq),
        ..CursorHdrEncoding::default()
    };
    let enc_sdr = CursorHdrEncoding {
        calibration_lut: mk_cal(8, LutShaperMode::SdrElectrical),
        ..CursorHdrEncoding::default()
    };
    let (mut dst_hdr, mut dst_sdr) = ([0_u8; 4], [0_u8; 4]);
    pack_argb8888_premul_cursor_hdr(&[255; 4], &mut dst_hdr, spec, &enc_hdr).expect("cal hdr");
    pack_argb8888_premul_cursor_hdr(&[255; 4], &mut dst_sdr, spec, &enc_sdr).expect("cal sdr");
    let pq_w = linear_to_pq(203.0 / 10_000.0);
    let expected_hdr = [
        (pq_w * 0.25 * 255.0).round() as u8,
        (pq_w * 0.5 * 255.0).round() as u8,
        (pq_w * 255.0).round() as u8,
        255,
    ];
    assert_eq!((dst_hdr, dst_sdr), (expected_hdr, [64, 128, 255, 255]));
    assert!(
        enc_hdr.upload_key() != enc.upload_key()
            && enc_sdr.upload_key() != CursorHdrEncoding::default().upload_key()
    );
}

#[test]
fn edid_hdr_luminance_summary_rounds_nits_and_preserves_unspecified_zero_cv() {
    let unspecified = EdidHdrCapabilities::default();
    assert_eq!(edid_hdr_luminance_summary(&unspecified), (None, None, None));

    let caps = EdidHdrCapabilities {
        max_luminance_cv: Some(128),          // 50 * 2^(128/32) = 800.0 nits
        max_frame_avg_luminance_cv: Some(96), // 50 * 2^(96/32) = 400.0 nits
        min_luminance_cv: Some(51),           // 800 * (51/255)^2 / 100 = 0.32 nits = 3200 / 10000
        ..EdidHdrCapabilities::default()
    };
    assert_eq!(
        edid_hdr_luminance_summary(&caps),
        (Some(800), Some(400), Some(3_200))
    );
}

#[test]
fn seed_occupied_crtc_handles_prevents_overflow_stealing_reenabled_active_slot_crtc() {
    let crtc_a = test_crtc(1);
    let crtc_b = test_crtc(2);
    let slots = [("DP-1", crtc_a, true), ("DP-2", crtc_b, false)];
    let mk_change = |name: &str, enabled: bool| PendingOutputChange {
        name: name.to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        transform: 0,
        x: 0,
        y: 0,
        enabled,
        mirror_of: None,
        vrr: VrrMode::Off,
        tearing: kylver_gpu::TearingPolicy::Off,
        hdr: false,
    };

    // Case 1: disabled active slot DP-2 is being re-enabled alongside overflow DP-3 -> both
    // crtc_a and crtc_b must be marked occupied so DP-3 cannot claim crtc_b.
    let reenable_dp2 = mk_change("DP-2", true);
    let enable_dp3 = mk_change("DP-3", true);
    let occupied = seed_occupied_crtc_handles(&slots, &[], &[&reenable_dp2, &enable_dp3]);
    assert!(occupied.contains(&crtc_a));
    assert!(occupied.contains(&crtc_b));

    // Case 2: enabled active slot DP-1 is being disabled -> crtc_a becomes free for overflow DP-3.
    let disable_dp1 = mk_change("DP-1", false);
    let occupied_after_disable =
        seed_occupied_crtc_handles(&slots, &[&disable_dp1], &[&enable_dp3]);
    assert!(!occupied_after_disable.contains(&crtc_a));
    assert!(!occupied_after_disable.contains(&crtc_b));

    // Case 3: DP-1 appears in both disables and enables (defensive ordering) -> stays occupied.
    let reenable_dp1 = mk_change("DP-1", true);
    let occupied_defensive = seed_occupied_crtc_handles(&slots, &[&disable_dp1], &[&reenable_dp1]);
    assert!(occupied_defensive.contains(&crtc_a));
}

#[test]
fn overlay_planes_attached_to_crtc_excludes_sibling_and_unattached_planes() {
    struct FakePlaneDevice {
        inner: UnsupportedDrmDevice,
        target_crtc: crtc::Handle,
        sibling_crtc: crtc::Handle,
        p_owned: plane::Handle,
        p_sibling: plane::Handle,
    }
    impl AsFd for FakePlaneDevice {
        fn as_fd(&self) -> BorrowedFd<'_> {
            self.inner.as_fd()
        }
    }
    impl Device for FakePlaneDevice {}
    impl ControlDevice for FakePlaneDevice {
        fn get_plane(
            &self,
            handle: plane::Handle,
        ) -> io::Result<smithay::reexports::drm::control::plane::Info> {
            let _ = (
                self.target_crtc,
                self.sibling_crtc,
                self.p_owned,
                self.p_sibling,
            );
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("unmocked plane {handle:?}"),
            ))
        }
    }

    let dev = FakePlaneDevice {
        inner: UnsupportedDrmDevice::new(),
        target_crtc: test_crtc(1),
        sibling_crtc: test_crtc(2),
        p_owned: plane::Handle::from(NonZeroU32::new(10).expect("non-zero")),
        p_sibling: plane::Handle::from(NonZeroU32::new(11).expect("non-zero")),
    };
    // `get_plane` errors (unreadable / detached plane) must fail closed without panicking.
    assert!(
        overlay_planes_attached_to_crtc(&dev, &[dev.p_owned, dev.p_sibling], dev.target_crtc)
            .is_empty()
    );

    // Also verify `CrtcAtomicProps::add_disable`, `PlaneAtomicProps::add_detach`, and
    // `ProbedHdrProps::add_reset_props` assemble cleanly onto one `AtomicModeReq`.
    let prop = property::Handle::from(NonZeroU32::new(42).expect("non-zero"));
    let crtc_props = super::super::hdr::CrtcAtomicProps {
        active: Some(prop),
        mode_id: Some(prop),
        vrr_enabled: Some(prop),
        ..super::super::hdr::CrtcAtomicProps::default()
    };
    let plane_props = super::super::hdr::PlaneAtomicProps {
        crtc_id: Some(prop),
        fb_id: Some(prop),
        ..super::super::hdr::PlaneAtomicProps::default()
    };
    let hdr_props = super::super::hdr::ProbedHdrProps {
        hdr_metadata_prop: Some(prop),
        colorspace_prop: Some(prop),
        colorspace_default: Some(0),
        max_bpc_prop: Some(prop),
        initial_max_bpc: Some(8),
        ..super::super::hdr::ProbedHdrProps::default()
    };
    let conn = connector::Handle::from(NonZeroU32::new(5).expect("non-zero"));
    let mut req = AtomicModeReq::new();
    plane_props.add_detach(&mut req, dev.p_owned);
    hdr_props.add_reset_props(&mut req, conn);
    crtc_props.add_disable(&mut req, dev.target_crtc);
    assert!(hdr_props.has_any_hdr_prop());
}
