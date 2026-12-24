// SPDX-License-Identifier: MIT

use std::fs::File;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::Arc;

use kylver_core::WindowId;
use kylver_core::hdr::icc::{MAX_ICC_BAD_SIZE_BYTES, MAX_ICC_SUPPORTED_BYTES, parse_icc_profile};
use kylver_core::hdr::mul_mat3_vec3;
use kylver_gpu::{INPUT_KIND_ICC_LUT_3D, INPUT_KIND_ICC_MATRIX_TRC};
use moxcms::{
    ColorProfile, DataColorSpace, LutMultidimensionalType, LutStore, LutWarehouse, Matrix3d,
    RenderingIntent, ToneReprCurve, Vector3d, WHITE_POINT_D50,
};
use smithay::input::pointer::CursorImageStatus;
use smithay::reexports::wayland_server::Display;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use wayland_client::Proxy;
use wayland_protocols::wp::color_management::v1::client::{
    wp_color_manager_v1::{Feature, RenderIntent},
    wp_image_description_creator_icc_v1::Error as IccError,
    wp_image_description_v1::{Cause as ImageDescCause, Error as ImageDescError},
};

use super::ColorManagementState;
use super::MAX_CACHED_CPU_ICC_PROFILES;
use super::tests::{flush_round, setup_pair};
use super::types::{IccSurfaceMeta, SurfaceColorDescription, surface_color_description};
use crate::backend::scene::{
    IccProbeInputs, collect_lock_icc_digests, probe_icc_uniforms_and_hashes,
    visible_surface_icc_digests,
};
use crate::state::{DndIcon, KylverState};

pub(super) fn memfd_with_bytes(name: &str, bytes: &[u8]) -> OwnedFd {
    let fd = rustix::fs::memfd_create(name, rustix::fs::MemfdFlags::CLOEXEC).expect("memfd");
    let mut file = File::from(fd);
    std::io::Write::write_all(&mut file, bytes).expect("write memfd");
    file.into()
}

fn memfd_sparse(name: &str, size: u64) -> OwnedFd {
    let fd = rustix::fs::memfd_create(name, rustix::fs::MemfdFlags::CLOEXEC).expect("memfd");
    rustix::fs::ftruncate(&fd, size).expect("ftruncate");
    fd
}

fn encode_srgb_v4() -> Vec<u8> {
    ColorProfile::new_srgb().encode().expect("encode sRGB")
}

pub(super) fn encode_display_p3_v4() -> Vec<u8> {
    ColorProfile::new_display_p3()
        .encode()
        .expect("encode Display-P3")
}

fn encode_a2b_lut_v4() -> Vec<u8> {
    let mut profile = ColorProfile::new_srgb();
    let m = profile.colorant_matrix();
    let mat = [
        [m.v[0][0] as f32, m.v[0][1] as f32, m.v[0][2] as f32],
        [m.v[1][0] as f32, m.v[1][1] as f32, m.v[1][2] as f32],
        [m.v[2][0] as f32, m.v[2][1] as f32, m.v[2][2] as f32],
    ];
    let scale_denom = 1.0 + 32767.0 / 32768.0;
    let mut clut = Vec::with_capacity(2 * 2 * 2 * 3);
    for idx in 0..8usize {
        let r = (idx / 4) as f32;
        let g = ((idx / 2) % 2) as f32;
        let b = (idx % 2) as f32;
        let xyz = mul_mat3_vec3(mat, [r, g, b]);
        for c in xyz {
            clut.push(((c / scale_denom).clamp(0.0, 1.0) * 65535.0).round() as u16);
        }
    }
    let identity_curve = ToneReprCurve::Parametric(vec![1.0]);
    let mut grid_points = [0u8; 16];
    grid_points[0] = 2;
    grid_points[1] = 2;
    grid_points[2] = 2;
    profile.pcs = DataColorSpace::Xyz;
    profile.white_point = WHITE_POINT_D50.to_xyzd();
    profile.rendering_intent = RenderingIntent::Perceptual;
    profile.lut_a_to_b_perceptual = Some(LutWarehouse::Multidimensional(LutMultidimensionalType {
        num_input_channels: 3,
        num_output_channels: 3,
        grid_points,
        clut: Some(LutStore::Store16(clut)),
        a_curves: vec![identity_curve.clone(); 3],
        b_curves: vec![identity_curve.clone(); 3],
        m_curves: vec![identity_curve; 3],
        matrix: Matrix3d::IDENTITY,
        bias: Vector3d::default(),
    }));
    profile.encode().expect("encode A2B LUT ICC")
}

fn patch_header(mut bytes: Vec<u8>, offset: usize, value: &[u8]) -> Vec<u8> {
    bytes[offset..offset + value.len()].copy_from_slice(value);
    bytes
}

fn collect_icc_surface_descs(
    state: &KylverState,
) -> (SurfaceColorDescription, SurfaceColorDescription) {
    let keys: Vec<_> = state
        .color_management
        .surfaces_by_wl
        .keys()
        .cloned()
        .collect();
    let mut found_mt = None;
    let mut found_lut = None;
    for key in keys {
        let client = state
            .display_handle
            .get_client(key.clone())
            .expect("client");
        let wl = client
            .object_from_protocol_id::<WlSurface>(&state.display_handle, key.protocol_id())
            .expect("wl_surface");
        let desc = surface_color_description(&wl).expect("desc");
        if desc.icc.expect("icc meta").is_lut3d {
            found_lut = Some(desc);
        } else {
            found_mt = Some(desc);
        }
    }
    (
        found_mt.expect("matrix+TRC desc"),
        found_lut.expect("LUT desc"),
    )
}

#[test]
fn color_manager_advertises_icc_v2_v4_feature() {
    let (_d, _s, _c, _eq, cl) = setup_pair(3);
    assert!(cl.features.contains(&(Feature::IccV2V4 as u32)));
}

#[test]
fn icc_creator_enforces_incomplete_set_and_already_set() {
    let (mut d, mut s, conn, mut eq, mut cl) = setup_pair(3);
    let qh = eq.handle();
    let creator = cl.cm_mgr.clone().expect("cm").create_icc_creator(&qh, ());
    let _desc = creator.create(&qh, ());
    flush_round(&mut d, &mut s, &mut eq, &mut cl);
    assert_eq!(
        conn.protocol_error().expect("incomplete_set").code,
        IccError::IncompleteSet as u32
    );

    let (mut d2, mut s2, conn2, mut eq2, mut cl2) = setup_pair(3);
    let qh2 = eq2.handle();
    let creator2 = cl2
        .cm_mgr
        .clone()
        .expect("cm2")
        .create_icc_creator(&qh2, ());
    let bytes = encode_srgb_v4();
    let fd = memfd_with_bytes("icc-dup", &bytes);
    creator2.set_icc_file(fd.as_fd(), 0, bytes.len() as u32);
    creator2.set_icc_file(fd.as_fd(), 0, bytes.len() as u32);
    flush_round(&mut d2, &mut s2, &mut eq2, &mut cl2);
    assert_eq!(
        conn2.protocol_error().expect("already_set").code,
        IccError::AlreadySet as u32
    );
}

#[test]
fn icc_creator_enforces_bad_fd_for_pipe_and_write_only_file() {
    let (mut d, mut s, conn, mut eq, mut cl) = setup_pair(3);
    let qh = eq.handle();
    let creator = cl.cm_mgr.clone().expect("cm").create_icc_creator(&qh, ());
    let (read_pipe, _write_pipe) = rustix::pipe::pipe().expect("pipe");
    creator.set_icc_file(read_pipe.as_fd(), 0, 128);
    flush_round(&mut d, &mut s, &mut eq, &mut cl);
    assert_eq!(
        conn.protocol_error().expect("pipe bad_fd").code,
        IccError::BadFd as u32
    );

    let (mut d2, mut s2, conn2, mut eq2, mut cl2) = setup_pair(3);
    let qh2 = eq2.handle();
    let creator2 = cl2
        .cm_mgr
        .clone()
        .expect("cm2")
        .create_icc_creator(&qh2, ());
    let tmp = tempfile::NamedTempFile::new().expect("tmp");
    let write_only = File::options()
        .write(true)
        .open(tmp.path())
        .expect("open write_only");
    creator2.set_icc_file(write_only.as_fd(), 0, 128);
    flush_round(&mut d2, &mut s2, &mut eq2, &mut cl2);
    assert_eq!(
        conn2.protocol_error().expect("write_only bad_fd").code,
        IccError::BadFd as u32
    );
}

#[test]
fn icc_creator_enforces_bad_size_and_out_of_file() {
    for length in [0_u32, MAX_ICC_BAD_SIZE_BYTES as u32 + 1] {
        let (mut d, mut s, conn, mut eq, mut cl) = setup_pair(3);
        let qh = eq.handle();
        let creator = cl.cm_mgr.clone().expect("cm").create_icc_creator(&qh, ());
        let fd = memfd_sparse("icc-size", 64);
        creator.set_icc_file(fd.as_fd(), 0, length);
        flush_round(&mut d, &mut s, &mut eq, &mut cl);
        assert_eq!(
            conn.protocol_error().expect("bad_size").code,
            IccError::BadSize as u32,
            "length={length}"
        );
    }

    for (offset, length) in [(16_u32, 64_u32), (u32::MAX - 10, 100)] {
        let (mut d, mut s, conn, mut eq, mut cl) = setup_pair(3);
        let qh = eq.handle();
        let creator = cl.cm_mgr.clone().expect("cm").create_icc_creator(&qh, ());
        let fd = memfd_sparse("icc-oof", 64);
        creator.set_icc_file(fd.as_fd(), offset, length);
        flush_round(&mut d, &mut s, &mut eq, &mut cl);
        assert_eq!(
            conn.protocol_error().expect("out_of_file").code,
            IccError::OutOfFile as u32,
            "offset={offset} length={length}"
        );
    }
}

#[test]
fn icc_creator_fails_gracefully_for_oversize_unsupported_malformed_and_os_error() {
    let (mut d, mut s, conn, mut eq, mut cl) = setup_pair(3);
    let qh = eq.handle();
    let cm = cl.cm_mgr.clone().expect("cm");

    // (4 MiB, 32 MiB] MUST fail with Unsupported, NOT protocol error BadSize.
    let over_4m = (MAX_ICC_SUPPORTED_BYTES + 1) as u32;
    let c_big = cm.create_icc_creator(&qh, ());
    let big_fd = memfd_sparse("icc-over-4m", u64::from(over_4m));
    c_big.set_icc_file(big_fd.as_fd(), 0, over_4m);
    let _d_big = c_big.create(&qh, ());

    let c_link = cm.create_icc_creator(&qh, ());
    let link_bytes = patch_header(encode_srgb_v4(), 12, b"link");
    let link_fd = memfd_with_bytes("icc-link", &link_bytes);
    c_link.set_icc_file(link_fd.as_fd(), 0, link_bytes.len() as u32);
    let _d_link = c_link.create(&qh, ());

    let c_cmyk = cm.create_icc_creator(&qh, ());
    let cmyk_bytes = patch_header(encode_srgb_v4(), 16, b"CMYK");
    let cmyk_fd = memfd_with_bytes("icc-cmyk", &cmyk_bytes);
    c_cmyk.set_icc_file(cmyk_fd.as_fd(), 0, cmyk_bytes.len() as u32);
    let _d_cmyk = c_cmyk.create(&qh, ());

    let c_bad = cm.create_icc_creator(&qh, ());
    let bad_bytes = b"not an icc profile at all".repeat(8);
    let bad_fd = memfd_with_bytes("icc-bad", &bad_bytes);
    c_bad.set_icc_file(bad_fd.as_fd(), 0, bad_bytes.len() as u32);
    let _d_bad = c_bad.create(&qh, ());

    let dir = tempfile::tempdir().expect("tempdir");
    let dir_file = File::open(dir.path()).expect("open dir");
    let c_os = cm.create_icc_creator(&qh, ());
    c_os.set_icc_file(dir_file.as_fd(), 0, 16);
    let _d_os = c_os.create(&qh, ());

    flush_round(&mut d, &mut s, &mut eq, &mut cl);
    assert!(
        conn.protocol_error().is_none(),
        "no protocol error expected"
    );
    assert_eq!(
        cl.failed_causes,
        vec![
            ImageDescCause::Unsupported as u32,
            ImageDescCause::Unsupported as u32,
            ImageDescCause::Unsupported as u32,
            ImageDescCause::Unsupported as u32,
            ImageDescCause::OperatingSystem as u32,
        ]
    );
}

#[test]
fn icc_creator_commits_matrix_and_lut_profiles_and_hashes_digest() {
    let (mut d, mut s, conn, mut eq, mut cl) = setup_pair(3);
    let qh = eq.handle();
    let cm = cl.cm_mgr.clone().expect("cm");
    let comp = cl.compositor.clone().expect("compositor");
    let surf_mt = comp.create_surface(&qh, ());
    let cm_surf_mt = cm.get_surface(&surf_mt, &qh, ());
    let surf_lut = comp.create_surface(&qh, ());
    let cm_surf_lut = cm.get_surface(&surf_lut, &qh, ());

    let srgb_bytes = encode_srgb_v4();
    let srgb_expected = parse_icc_profile(&srgb_bytes).expect("parse sRGB");
    let c_mt = cm.create_icc_creator(&qh, ());
    let mt_fd = memfd_with_bytes("icc-srgb", &srgb_bytes);
    c_mt.set_icc_file(mt_fd.as_fd(), 0, srgb_bytes.len() as u32);
    let desc_mt = c_mt.create(&qh, ());

    let lut_bytes = encode_a2b_lut_v4();
    let lut_expected = parse_icc_profile(&lut_bytes).expect("parse A2B");
    let c_lut = cm.create_icc_creator(&qh, ());
    let lut_fd = memfd_with_bytes("icc-lut", &lut_bytes);
    c_lut.set_icc_file(lut_fd.as_fd(), 0, lut_bytes.len() as u32);
    let desc_lut = c_lut.create(&qh, ());

    flush_round(&mut d, &mut s, &mut eq, &mut cl);
    assert_eq!(cl.ready_ids.len(), 2);

    cm_surf_mt.set_image_description(&desc_mt, RenderIntent::Perceptual);
    desc_mt.destroy();
    surf_mt.commit();
    cm_surf_lut.set_image_description(&desc_lut, RenderIntent::Perceptual);
    desc_lut.destroy();
    surf_lut.commit();
    flush_round(&mut d, &mut s, &mut eq, &mut cl);

    let (mt_desc, lut_desc) = collect_icc_surface_descs(&s);
    assert_eq!(mt_desc.icc.expect("mt").digest, srgb_expected.digest());
    assert_eq!(lut_desc.icc.expect("lut").digest, lut_expected.digest());
    assert!(mt_desc.requires_hdr_shader_on_sdr_output());
    assert!(lut_desc.requires_hdr_shader_on_sdr_output());

    let p3_compiled = parse_icc_profile(&encode_display_p3_v4()).expect("parse P3");
    let mut alt_mt_desc = mt_desc;
    alt_mt_desc.icc = Some(IccSurfaceMeta {
        digest: p3_compiled.digest(),
        is_lut3d: false,
        rgb_to_bt2020: mt_desc.icc.expect("mt").rgb_to_bt2020,
    });
    let out_id = s.primary_output().expect("primary").id;
    let probe = probe_icc_uniforms_and_hashes(
        &s,
        out_id,
        IccProbeInputs {
            mt_desc,
            lut_desc,
            alt_mt_desc,
        },
    );
    assert_eq!(probe.matrix_trc_input_kind, INPUT_KIND_ICC_MATRIX_TRC);
    assert_eq!(probe.lut_3d_input_kind, INPUT_KIND_ICC_LUT_3D);
    assert!(probe.quad_hashes_differ);
    assert!(probe.backdrop_hashes_differ);
    assert!(conn.protocol_error().is_none());
}

#[test]
fn icc_creator_denies_get_information_on_client_profile() {
    let (mut d, mut s, conn, mut eq, mut cl) = setup_pair(3);
    let qh = eq.handle();
    let cm = cl.cm_mgr.clone().expect("cm");
    let srgb_bytes = encode_srgb_v4();
    let c_info = cm.create_icc_creator(&qh, ());
    let info_fd = memfd_with_bytes("icc-info", &srgb_bytes);
    c_info.set_icc_file(info_fd.as_fd(), 0, srgb_bytes.len() as u32);
    let desc_info = c_info.create(&qh, ());
    flush_round(&mut d, &mut s, &mut eq, &mut cl);
    let _info = desc_info.get_information(&qh, ());
    flush_round(&mut d, &mut s, &mut eq, &mut cl);
    assert_eq!(
        conn.protocol_error().expect("no_information").code,
        ImageDescError::NoInformation as u32
    );
}

#[test]
fn icc_full_digest_hashes_distinguish_matching_prefix_16_bytes() {
    let (_d, s, _conn, _eq, _cl) = setup_pair(3);
    let srgb_bytes = encode_srgb_v4();
    let srgb_digest = parse_icc_profile(&srgb_bytes).expect("parse sRGB").digest();
    let mut alt_digest = srgb_digest;
    alt_digest[31] ^= 0x01;
    assert_eq!(srgb_digest[..16], alt_digest[..16]);

    let mt_desc = SurfaceColorDescription {
        icc: Some(IccSurfaceMeta {
            digest: srgb_digest,
            is_lut3d: false,
            rgb_to_bt2020: kylver_core::hdr::identity_mat3(),
        }),
        ..SurfaceColorDescription::default_sdr(false)
    };
    let alt_mt_desc = SurfaceColorDescription {
        icc: Some(IccSurfaceMeta {
            digest: alt_digest,
            is_lut3d: false,
            rgb_to_bt2020: kylver_core::hdr::identity_mat3(),
        }),
        ..SurfaceColorDescription::default_sdr(false)
    };
    let out_id = s.primary_output().expect("primary").id;
    let probe = probe_icc_uniforms_and_hashes(
        &s,
        out_id,
        IccProbeInputs {
            mt_desc,
            lut_desc: mt_desc,
            alt_mt_desc,
        },
    );
    assert!(probe.quad_hashes_differ);
    assert!(probe.backdrop_hashes_differ);
}

#[test]
fn cpu_icc_cache_lru_promotes_entry_on_read() {
    let mut cm = ColorManagementState::new();
    let base_bytes = encode_srgb_v4();
    let mut digests = Vec::with_capacity(MAX_CACHED_CPU_ICC_PROFILES + 1);
    for idx in 0..=MAX_CACHED_CPU_ICC_PROFILES {
        // Patch the unused header reserved bytes (offset 84..88) so each profile has a unique digest.
        let bytes = patch_header(base_bytes.clone(), 84, &(idx as u32).to_be_bytes());
        let compiled = Arc::new(parse_icc_profile(&bytes).expect("parse variant ICC"));
        digests.push(compiled.digest());
        if idx < MAX_CACHED_CPU_ICC_PROFILES {
            cm.store_icc_profile(compiled);
        } else {
            // Read entry 0 to promote it past entry 1 before triggering eviction.
            assert!(cm.icc_profile_ref(digests[0]).is_some());
            cm.store_icc_profile(compiled);
        }
    }
    assert!(cm.icc_profile_ref(digests[0]).is_some());
    assert!(cm.icc_profile_ref(digests[1]).is_none());
    assert!(
        cm.icc_profile_ref(digests[MAX_CACHED_CPU_ICC_PROFILES])
            .is_some()
    );
}

struct IccPair<'a> {
    display: &'a mut Display<KylverState>,
    state: &'a mut KylverState,
    eq: &'a mut wayland_client::EventQueue<super::tests::ColorClient>,
    cl: &'a mut super::tests::ColorClient,
}

fn commit_icc_surface(pair: &mut IccPair<'_>, bytes: &[u8]) -> WlSurface {
    let qh = pair.eq.handle();
    let cm = pair.cl.cm_mgr.clone().expect("cm");
    let comp = pair.cl.compositor.clone().expect("compositor");
    let surf = comp.create_surface(&qh, ());
    let cm_surf = cm.get_surface(&surf, &qh, ());
    let creator = cm.create_icc_creator(&qh, ());
    let fd = memfd_with_bytes("icc-aux", bytes);
    creator.set_icc_file(fd.as_fd(), 0, bytes.len() as u32);
    let desc = creator.create(&qh, ());
    flush_round(pair.display, pair.state, pair.eq, pair.cl);
    cm_surf.set_image_description(&desc, RenderIntent::Perceptual);
    desc.destroy();
    surf.commit();
    flush_round(pair.display, pair.state, pair.eq, pair.cl);

    let key = pair
        .state
        .color_management
        .surfaces_by_wl
        .keys()
        .find(|id| id.protocol_id() == surf.id().protocol_id())
        .cloned()
        .expect("server surface id");
    let client = pair
        .state
        .display_handle
        .get_client(key.clone())
        .expect("client");
    client
        .object_from_protocol_id::<WlSurface>(&pair.state.display_handle, key.protocol_id())
        .expect("server wl_surface")
}

#[test]
fn visible_and_lock_icc_digests_include_cursor_dnd_and_lock_surfaces() {
    let (mut d, mut s, conn, mut eq, mut cl) = setup_pair(3);
    let srgb_bytes = encode_srgb_v4();
    let p3_bytes = encode_display_p3_v4();
    let lut_bytes = encode_a2b_lut_v4();
    let srgb_digest = parse_icc_profile(&srgb_bytes).expect("sRGB").digest();
    let p3_digest = parse_icc_profile(&p3_bytes).expect("P3").digest();
    let lut_digest = parse_icc_profile(&lut_bytes).expect("LUT").digest();

    let (cursor_srv, dnd_srv, lock_srv) = {
        let mut pair = IccPair {
            display: &mut d,
            state: &mut s,
            eq: &mut eq,
            cl: &mut cl,
        };
        (
            commit_icc_surface(&mut pair, &srgb_bytes),
            commit_icc_surface(&mut pair, &p3_bytes),
            commit_icc_surface(&mut pair, &lut_bytes),
        )
    };
    assert!(conn.protocol_error().is_none());

    s.cursor_status = CursorImageStatus::Surface(cursor_srv.clone());
    s.dnd_icon = Some(DndIcon {
        surface: dnd_srv,
        offset: (0, 0).into(),
    });
    let out_id = s.primary_output().expect("primary").id;
    let visible = visible_surface_icc_digests(&s, out_id, None);
    assert!(visible.contains(&srgb_digest));
    assert!(visible.contains(&p3_digest));

    let isolated = visible_surface_icc_digests(&s, out_id, Some(WindowId(999)));
    assert!(isolated.contains(&srgb_digest));
    assert!(!isolated.contains(&p3_digest));

    let lock_digests = collect_lock_icc_digests(Some(&lock_srv), Some(&cursor_srv));
    assert!(lock_digests.contains(&lut_digest));
    assert!(lock_digests.contains(&srgb_digest));
}
