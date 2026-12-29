// SPDX-License-Identifier: MIT

use std::os::fd::AsFd;

use super::super::{
    CaptureSourceDmabuf, CaptureSourceSurface, DmabufBlitRequest,
    capture_dmabuf_formats_from_storage_modifiers, is_hdr_capture_dmabuf_fourcc,
    is_supported_capture_dmabuf_fourcc, should_use_fused_capture_context,
    validate_capture_dmabuf_desc, validate_capture_dmabuf_desc_scalable,
    validate_planar_capture_dmabuf_desc,
};
use super::{CaptureCropRect, GpuError};
use crate::client_import::DmabufPlaneDesc;
use crate::device::CaptureFormatModifier;
use crate::direct_scanout::{OutputTransform, ScanoutTransfer};
use crate::dmabuf_bridge::{
    CaptureTargetContents, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR,
};
use crate::format_table::{DRM_FORMAT_NV12, DRM_FORMAT_P010, P010StorageKind};
use crate::scanout_target::ScanoutDmabufDesc;

#[test]
fn planar_fourccs_classified_accurately() {
    assert!(is_supported_capture_dmabuf_fourcc(DRM_FORMAT_NV12));
    assert!(is_supported_capture_dmabuf_fourcc(DRM_FORMAT_P010));
    assert!(!is_hdr_capture_dmabuf_fourcc(DRM_FORMAT_NV12));
    assert!(is_hdr_capture_dmabuf_fourcc(DRM_FORMAT_P010));
}

#[test]
fn storage_modifier_negotiation_orders_storage_before_render_and_gates_odd_planar() {
    let tiled_render = 0x0100_0000_0000_0001_u64;
    let tiled_storage = 0x0100_0000_0000_0002_u64;
    let nv12_tiled = 0x0100_0000_0000_0003_u64;
    let modifiers = vec![
        CaptureFormatModifier {
            fourcc: DRM_FORMAT_ARGB8888,
            modifier: tiled_render,
            sampleable: true,
            renderable: true,
            storage_writable: false,
            p010_storage_kind: None,
        },
        CaptureFormatModifier {
            fourcc: DRM_FORMAT_ARGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: true,
            storage_writable: false,
            p010_storage_kind: None,
        },
        CaptureFormatModifier {
            fourcc: DRM_FORMAT_ARGB8888,
            modifier: tiled_storage,
            sampleable: true,
            renderable: true,
            storage_writable: true,
            p010_storage_kind: None,
        },
        CaptureFormatModifier {
            fourcc: DRM_FORMAT_NV12,
            modifier: nv12_tiled,
            sampleable: true,
            renderable: false,
            storage_writable: true,
            p010_storage_kind: None,
        },
        CaptureFormatModifier {
            fourcc: DRM_FORMAT_NV12,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: false,
            storage_writable: true,
            p010_storage_kind: None,
        },
        CaptureFormatModifier {
            fourcc: DRM_FORMAT_P010,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: false,
            storage_writable: true,
            p010_storage_kind: Some(P010StorageKind::Uint16),
        },
    ];

    assert!(capture_dmabuf_formats_from_storage_modifiers(&modifiers, false, None).is_empty());

    let even = capture_dmabuf_formats_from_storage_modifiers(&modifiers, true, Some((1920, 1080)));
    let argb = even
        .iter()
        .find(|f| f.fourcc == DRM_FORMAT_ARGB8888)
        .expect("ARGB8888 present");
    assert_eq!(
        argb.modifiers,
        vec![tiled_storage, DRM_FORMAT_MOD_LINEAR, tiled_render]
    );
    let nv12 = even
        .iter()
        .find(|f| f.fourcc == DRM_FORMAT_NV12)
        .expect("NV12 present for even size");
    assert_eq!(nv12.modifiers, vec![DRM_FORMAT_MOD_LINEAR, nv12_tiled]);
    assert!(even.iter().any(|f| f.fourcc == DRM_FORMAT_P010));

    for bad_size in [(1921, 1080), (1920, 1081), (0, 1080)] {
        let filtered =
            capture_dmabuf_formats_from_storage_modifiers(&modifiers, true, Some(bad_size));
        assert!(filtered.iter().any(|f| f.fourcc == DRM_FORMAT_ARGB8888));
        assert!(!filtered.iter().any(|f| f.fourcc == DRM_FORMAT_NV12));
        assert!(!filtered.iter().any(|f| f.fourcc == DRM_FORMAT_P010));
    }
}

#[test]
fn validate_scalable_and_planar_capture_descs() {
    let dummy = std::fs::File::open("/dev/null").expect("open /dev/null");
    let crop = CaptureCropRect::full(128, 72);
    let packed_plane = [DmabufPlaneDesc {
        fd: dummy.as_fd(),
        offset: 0,
        stride: 256,
    }];
    let scaled_packed = ScanoutDmabufDesc {
        width: 64,
        height: 36,
        fourcc: DRM_FORMAT_ARGB8888,
        modifier: DRM_FORMAT_MOD_LINEAR,
        planes: &packed_plane,
    };
    assert!(matches!(
        validate_capture_dmabuf_desc(&scaled_packed, crop, 4096),
        Err(GpuError::InvalidDimensions {
            width: 64,
            height: 36
        })
    ));
    assert!(validate_capture_dmabuf_desc_scalable(&scaled_packed, crop, 4096, true).is_ok());

    let nv12_planes = [
        DmabufPlaneDesc {
            fd: dummy.as_fd(),
            offset: 0,
            stride: 256,
        },
        DmabufPlaneDesc {
            fd: dummy.as_fd(),
            offset: 256 * 64,
            stride: 256,
        },
    ];
    let valid_nv12 = ScanoutDmabufDesc {
        width: 64,
        height: 64,
        fourcc: DRM_FORMAT_NV12,
        modifier: DRM_FORMAT_MOD_LINEAR,
        planes: &nv12_planes,
    };
    assert!(matches!(
        validate_capture_dmabuf_desc_scalable(&valid_nv12, crop, 4096, true),
        Err(GpuError::DmabufImport(_))
    ));
    let info = validate_planar_capture_dmabuf_desc(&valid_nv12, 4096, P010StorageKind::Uint16)
        .expect("valid NV12 desc");
    assert_eq!(info.fourcc, DRM_FORMAT_NV12);

    let odd_nv12 = ScanoutDmabufDesc {
        width: 63,
        ..valid_nv12
    };
    assert!(matches!(
        validate_planar_capture_dmabuf_desc(&odd_nv12, 4096, P010StorageKind::Uint16),
        Err(GpuError::InvalidDimensions {
            width: 63,
            height: 64
        })
    ));

    let short_uv_planes = [
        DmabufPlaneDesc {
            fd: dummy.as_fd(),
            offset: 0,
            stride: 256,
        },
        DmabufPlaneDesc {
            fd: dummy.as_fd(),
            offset: 256 * 64,
            stride: 32,
        },
    ];
    let short_uv = ScanoutDmabufDesc {
        planes: &short_uv_planes,
        ..valid_nv12
    };
    assert!(matches!(
        validate_planar_capture_dmabuf_desc(&short_uv, 4096, P010StorageKind::Uint16),
        Err(GpuError::DmabufImport(_))
    ));

    let p010_planes = [
        DmabufPlaneDesc {
            fd: dummy.as_fd(),
            offset: 0,
            stride: 256,
        },
        DmabufPlaneDesc {
            fd: dummy.as_fd(),
            offset: 256 * 64,
            stride: 256,
        },
    ];
    let p010 = ScanoutDmabufDesc {
        width: 128,
        height: 64,
        fourcc: DRM_FORMAT_P010,
        modifier: DRM_FORMAT_MOD_INVALID,
        planes: &p010_planes,
    };
    let p010_info = validate_planar_capture_dmabuf_desc(&p010, 4096, P010StorageKind::Unorm16)
        .expect("valid P010 desc");
    assert_eq!(p010_info.p010_storage_kind, Some(P010StorageKind::Unorm16));
}

#[test]
fn fused_routing_respects_planar_compression_scaling_and_external_sources() {
    let dummy = std::fs::File::open("/dev/null").expect("open /dev/null");
    let planes = [DmabufPlaneDesc {
        fd: dummy.as_fd(),
        offset: 0,
        stride: 256,
    }];
    let make_req = |fourcc, dst_size: (u32, u32), ext: bool, transform, transfer| {
        let src_desc = ScanoutDmabufDesc {
            width: 64,
            height: 64,
            fourcc: DRM_FORMAT_ARGB8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            planes: &planes,
        };
        let source = if ext {
            CaptureSourceSurface::from_dmabuf(CaptureSourceDmabuf {
                desc: src_desc,
                cache_key: 1,
                ready_sync_fd: None,
                source_transform: transform,
                transfer,
            })
        } else {
            CaptureSourceSurface {
                wgpu_texture: None,
                external_dmabuf: None,
                src_swap_rb: false,
            }
        };
        DmabufBlitRequest {
            source,
            crop: CaptureCropRect::full(64, 64),
            dst_buffer_id: None,
            dst: ScanoutDmabufDesc {
                width: dst_size.0,
                height: dst_size.1,
                fourcc,
                modifier: DRM_FORMAT_MOD_LINEAR,
                planes: &planes,
            },
            contents: CaptureTargetContents::Discard,
            hdr_tonemap: None,
        }
    };

    let nv12_req = make_req(
        DRM_FORMAT_NV12,
        (64, 64),
        true,
        OutputTransform::Normal,
        ScanoutTransfer::Sdr,
    );
    assert!(should_use_fused_capture_context(&nv12_req, false));
    assert!(should_use_fused_capture_context(&nv12_req, true));

    let scaled_rgb = make_req(
        DRM_FORMAT_ARGB8888,
        (32, 32),
        true,
        OutputTransform::Normal,
        ScanoutTransfer::Sdr,
    );
    assert!(!should_use_fused_capture_context(&scaled_rgb, false));
    assert!(should_use_fused_capture_context(&scaled_rgb, true));

    let rot_rgb = make_req(
        DRM_FORMAT_ARGB8888,
        (64, 64),
        true,
        OutputTransform::Rotate90,
        ScanoutTransfer::Sdr,
    );
    assert!(!should_use_fused_capture_context(&rot_rgb, false));
    assert!(should_use_fused_capture_context(&rot_rgb, true));

    let pq_rgb = make_req(
        DRM_FORMAT_ARGB8888,
        (64, 64),
        true,
        OutputTransform::Normal,
        ScanoutTransfer::St2084Pq,
    );
    assert!(!should_use_fused_capture_context(&pq_rgb, false));
    assert!(should_use_fused_capture_context(&pq_rgb, true));

    let no_ext_1to1 = make_req(
        DRM_FORMAT_ARGB8888,
        (64, 64),
        false,
        OutputTransform::Normal,
        ScanoutTransfer::Sdr,
    );
    assert!(!should_use_fused_capture_context(&no_ext_1to1, true));
}
