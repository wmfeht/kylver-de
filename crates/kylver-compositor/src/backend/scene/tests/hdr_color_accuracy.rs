// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_core::hdr::{LuminanceRange, bt1886_k, hlg_black_lift_beta};
use kylver_gpu::{
    BackdropContentFingerprint, COLOR_FLAG_GAMUT_INTENT_RELATIVE, INPUT_KIND_EXT_LINEAR,
    INPUT_KIND_HLG, INPUT_KIND_PQ, OutputTargetEncoding, QuadColorUniforms, SDR_EOTF_BT1886,
    SDR_EOTF_GAMMA22, SDR_EOTF_POWER, SDR_EOTF_SRGB_PIECEWISE,
};
use kylver_protocol::wayland::frog_color_management::{
    frog_color_managed_surface::FrogColorManagedSurface,
    frog_color_management_factory_v1::FrogColorManagementFactoryV1,
};
use kylver_tokens::hdr::{ClearableF32, HdrMetadataMode, OutputHdrPatch, SdrEotfMode};
use smithay::reexports::wayland_server::{Display, Resource};
use wayland_client::{
    Connection, Proxy, QueueHandle,
    backend::{
        ObjectData, ObjectId as ClientObjectId,
        protocol::{Argument, Message},
    },
    delegate_dispatch, delegate_noop,
    protocol::{wl_compositor::WlCompositor, wl_registry, wl_surface},
};

use super::{
    super::{
        backdrop::BackdropFingerprintHasher,
        hdr_helpers::{hash_quad_color_uniforms, mix_backdrop_color_uniforms},
        hdr_resolve::OutputHdrFrameState,
    },
    HandleEvent, TestDispatch,
    hdr::{make_hdr_test_state, make_output_spec, pq_test_desc},
    pump_wayland_client,
};
use crate::{
    color_management::{
        BT2020_PRIMARIES, ChromaticityCoords, DISPLAY_P3_PRIMARIES, REC709_PRIMARIES,
        SurfaceColorDescription, SurfaceColorRenderIntent, SurfaceColorRepresentation,
        SurfacePrimaries, SurfaceTransferFunction, edid_chromaticity_to_coords,
    },
    edid::{EdidChromaticity, EdidCieXy10},
    state::{ClientState, KylverState},
};

fn make_hdr_output_ctx(
    patch: &OutputHdrPatch,
) -> (
    Display<KylverState>,
    KylverState,
    kylver_core::OutputId,
    OutputHdrFrameState,
) {
    let (display, mut state) = make_hdr_test_state(64, 64);
    let out_id = state.core.focused_output();
    if let Some(out) = state.outputs.get_mut(out_id) {
        out.info.hdr_enabled = true;
    }
    let name = state.outputs.get(out_id).expect("output").info.name.clone();
    state
        .hdr_store
        .upsert_output_patch(&name, None, patch, false)
        .expect("patch output");
    let ctx = OutputHdrFrameState::resolve(
        &state,
        make_output_spec(out_id, OutputTargetEncoding::HdrPqScanout),
        false,
    );
    (display, state, out_id, ctx)
}

fn scrgb_desc(render_intent: SurfaceColorRenderIntent) -> SurfaceColorDescription {
    SurfaceColorDescription {
        transfer: SurfaceTransferFunction::ExtLinear,
        min_lum_nits: 0.0,
        max_lum_nits: 80.0,
        reference_lum_nits: 200.0,
        target_min_lum_nits: 0.002,
        target_max_lum_nits: 1000.0,
        render_intent,
        is_windows_scrgb: true,
        ..Default::default()
    }
}

fn min_floor_patch() -> OutputHdrPatch {
    OutputHdrPatch {
        min_luminance_nits: Some(ClearableF32::Value(0.05)),
        desktop_sdr_white_nits: Some(300.0),
        link_desktop_to_sdr_default: Some(false),
        ..Default::default()
    }
}

fn calibration_patch(
    hdr_metadata_mode: HdrMetadataMode,
    calibration_enabled: bool,
) -> OutputHdrPatch {
    OutputHdrPatch {
        hdr_metadata_mode: Some(hdr_metadata_mode),
        calibration_enabled: Some(calibration_enabled),
        calibration_min_nits: Some(ClearableF32::Value(0.02)),
        calibration_peak_nits: Some(ClearableF32::Value(140.0)),
        ..Default::default()
    }
}

fn xy10(x_1024: u16, y_1024: u16) -> EdidCieXy10 {
    EdidCieXy10 { x_1024, y_1024 }
}

fn sample_edid_chromaticity() -> EdidChromaticity {
    EdidChromaticity {
        red: xy10(696, 328),
        green: xy10(271, 707),
        blue: xy10(154, 61),
        white: xy10(320, 337),
    }
}

fn sample_measured_primaries() -> ChromaticityCoords {
    [
        [0.675, 0.322],
        [0.268, 0.688],
        [0.151, 0.062],
        [0.3127, 0.3290],
    ]
}

fn quad_hash(val: QuadColorUniforms) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    hash_quad_color_uniforms(&mut h, Some(val));
    h
}

fn backdrop_hash(val: QuadColorUniforms) -> BackdropContentFingerprint {
    let mut h = BackdropFingerprintHasher::new();
    mix_backdrop_color_uniforms(&mut h, Some(val));
    h.finish()
}

#[test]
fn explicit_srgb_and_compound_power24_preserve_piecewise() {
    let (_d, _state, _out_id, hdr_ctx) = make_hdr_output_ctx(&OutputHdrPatch::default());
    let repr = SurfaceColorRepresentation::default();
    let untagged = hdr_ctx
        .resolve_color_uniforms_from_meta(None, None, repr, false)
        .expect("untagged");
    assert_eq!(
        (
            hdr_ctx.default_sdr_eotf,
            hdr_ctx.chrome_premul.sdr_eotf_mode,
            untagged.sdr_eotf_mode
        ),
        (SdrEotfMode::Gamma22, SDR_EOTF_GAMMA22, SDR_EOTF_GAMMA22)
    );

    for tf in [
        SurfaceTransferFunction::SrgbPiecewise,
        SurfaceTransferFunction::CompoundPower24,
    ] {
        let desc = SurfaceColorDescription {
            transfer: tf,
            ..SurfaceColorDescription::default()
        };
        let u = hdr_ctx
            .resolve_color_uniforms_from_meta(None, Some(desc), repr, false)
            .expect("srgb");
        assert_eq!(u.sdr_eotf_mode, SDR_EOTF_SRGB_PIECEWISE, "{tf:?}");
    }

    let power_u = hdr_ctx
        .resolve_color_uniforms_from_meta(
            None,
            Some(SurfaceColorDescription {
                transfer: SurfaceTransferFunction::Power(3.2),
                ..Default::default()
            }),
            repr,
            false,
        )
        .expect("power");
    assert_eq!(power_u.sdr_eotf_mode, SDR_EOTF_POWER);
    assert!((power_u.params_a[1] - 3.2).abs() < 1e-4);
}

#[test]
fn bt1886_packs_k_and_falls_back_to_reference_luminance() {
    let (_d, mut state, out_id, hdr_ctx) = make_hdr_output_ctx(&OutputHdrPatch::default());
    let repr = SurfaceColorRepresentation::default();
    let bt1886_desc = SurfaceColorDescription {
        transfer: SurfaceTransferFunction::Bt1886,
        min_lum_nits: 0.1,
        max_lum_nits: 100.0,
        reference_lum_nits: 200.0,
        ..Default::default()
    };
    let u = hdr_ctx
        .resolve_color_uniforms_from_meta(None, Some(bt1886_desc), repr, false)
        .expect("bt1886");
    let expected_k = bt1886_k(LuminanceRange {
        min_nits: 0.1,
        max_nits: 100.0,
    });
    assert_eq!(u.sdr_eotf_mode, SDR_EOTF_BT1886);
    assert!((u.params_c[3] - expected_k).abs() < 1e-5);

    let fb_u = hdr_ctx
        .resolve_color_uniforms_from_meta(
            None,
            Some(SurfaceColorDescription {
                max_lum_nits: 0.0,
                ..bt1886_desc
            }),
            repr,
            false,
        )
        .expect("bt1886 fallback");
    let fb_k = bt1886_k(LuminanceRange {
        min_nits: 0.1,
        max_nits: 200.0,
    });
    assert!((fb_u.params_c[3] - fb_k).abs() < 1e-5);

    if let Some(out) = state.outputs.get_mut(out_id) {
        out.info.hdr_enabled = false;
    }
    let sdr_u = OutputHdrFrameState::resolve(
        &state,
        make_output_spec(out_id, OutputTargetEncoding::SdrDirectBypass),
        false,
    )
    .resolve_color_uniforms_from_meta(None, Some(bt1886_desc), repr, false)
    .expect("sdr bt1886");
    assert_eq!(sdr_u.sdr_eotf_mode, SDR_EOTF_BT1886);
}

#[test]
fn render_intent_controls_gamut_flag_bpc_and_scrgb_scale() {
    let (_d, _s, _out, hdr_ctx) = make_hdr_output_ctx(&min_floor_patch());
    let repr = SurfaceColorRepresentation::default();
    let cases = [
        (SurfaceColorRenderIntent::Perceptual, 0, 120.0, 0.002, 0.05),
        (
            SurfaceColorRenderIntent::Relative,
            COLOR_FLAG_GAMUT_INTENT_RELATIVE,
            80.0,
            0.0,
            0.0,
        ),
        (
            SurfaceColorRenderIntent::RelativeBpc,
            COLOR_FLAG_GAMUT_INTENT_RELATIVE,
            80.0,
            0.002,
            0.05,
        ),
    ];
    for (intent, flag, ext_max, src_min, tgt_min) in cases {
        let u = hdr_ctx
            .resolve_color_uniforms_from_meta(None, Some(scrgb_desc(intent)), repr, false)
            .expect("scrgb");
        assert_eq!(
            (
                u.input_kind,
                u.color_flags & COLOR_FLAG_GAMUT_INTENT_RELATIVE
            ),
            (INPUT_KIND_EXT_LINEAR, flag),
            "{intent:?}"
        );
        assert!(
            (u.params_b[3] - ext_max).abs() < 1e-3
                && (u.black_params[0] - src_min).abs() < 1e-5
                && (u.black_params[1] - tgt_min).abs() < 1e-5
        );
    }
}

#[test]
fn pq_and_hlg_black_params_match_display_range() {
    let (_d, _s, _out, hdr_ctx) = make_hdr_output_ctx(&min_floor_patch());
    let repr = SurfaceColorRepresentation::default();
    let pq = SurfaceColorDescription {
        reference_lum_nits: 100.0,
        target_min_lum_nits: 0.005,
        ..pq_test_desc(1000)
    };
    let pq_u = hdr_ctx
        .resolve_color_uniforms_from_meta(None, Some(pq), repr, false)
        .expect("pq");
    assert_eq!(
        (pq_u.input_kind, pq_u.params_a[0].to_bits()),
        (INPUT_KIND_PQ, 1.0_f32.to_bits())
    );
    assert!(
        (pq_u.black_params[0] - 0.005).abs() < 1e-5 && (pq_u.black_params[1] - 0.05).abs() < 1e-5
    );

    let hlg = SurfaceColorDescription {
        transfer: SurfaceTransferFunction::Hlg,
        primaries: SurfacePrimaries::Bt2020,
        target_min_lum_nits: 0.25,
        ..Default::default()
    };
    let hlg_u = hdr_ctx
        .resolve_color_uniforms_from_meta(None, Some(hlg), repr, false)
        .expect("hlg");
    let expected_beta = hlg_black_lift_beta(kylver_core::hdr::HlgDisplayRange {
        min_lum_nits: 0.05,
        peak_nits: hdr_ctx.effective_peak_nits,
    });
    assert_eq!(
        (
            hlg_u.input_kind,
            hlg_u.black_params[0].to_bits(),
            hlg_u.black_params[1].to_bits()
        ),
        (INPUT_KIND_HLG, 0, 0)
    );
    assert!((hlg_u.black_params[2] - expected_beta).abs() < 1e-5 && expected_beta > 0.0);
}

#[test]
fn source_gamut_hint_and_uniform_hashes_distinguish_black_params() {
    let (_d, _s, _out, hdr_ctx) = make_hdr_output_ctx(&min_floor_patch());
    let repr = SurfaceColorRepresentation::default();
    let p3_hint = SurfaceColorDescription {
        target_primaries: DISPLAY_P3_PRIMARIES,
        ..pq_test_desc(1000)
    };
    let bt2020_full = SurfaceColorDescription {
        target_primaries: BT2020_PRIMARIES,
        ..pq_test_desc(1000)
    };
    assert_eq!(p3_hint.source_gamut_hint(), DISPLAY_P3_PRIMARIES);
    assert_eq!(pq_test_desc(1000).source_gamut_hint(), REC709_PRIMARIES);
    assert_eq!(bt2020_full.source_gamut_hint(), BT2020_PRIMARIES);

    let pq_u = hdr_ctx
        .resolve_color_uniforms_from_meta(None, Some(pq_test_desc(1000)), repr, false)
        .expect("pq");
    let with_floor = pq_u.with_black_floor(0.005, 0.05);
    let with_beta = pq_u.with_hlg_display_black(0.1);
    assert_ne!(
        (quad_hash(pq_u), quad_hash(pq_u), quad_hash(with_floor)),
        (
            quad_hash(with_floor),
            quad_hash(with_beta),
            quad_hash(with_beta)
        )
    );
    assert_ne!(
        (
            backdrop_hash(pq_u),
            backdrop_hash(pq_u),
            backdrop_hash(with_floor)
        ),
        (
            backdrop_hash(with_floor),
            backdrop_hash(with_beta),
            backdrop_hash(with_beta)
        )
    );
}

#[test]
fn output_color_description_prioritizes_measured_then_edid_and_keeps_pq_container_bt2020() {
    let (_d, mut state, out_id, _) = make_hdr_output_ctx(&OutputHdrPatch::default());
    let out_name = state.outputs.get(out_id).expect("output").info.name.clone();
    let edid_chrom = sample_edid_chromaticity();
    let measured = sample_measured_primaries();

    state
        .color_management
        .set_output_edid_primaries(out_id, Some(edid_chrom));
    let hdr_edid = state.output_color_description(out_id, 2, None);
    assert_eq!(
        (hdr_edid.primaries, hdr_edid.target_primaries),
        (
            SurfacePrimaries::Bt2020,
            edid_chromaticity_to_coords(edid_chrom)
        )
    );

    state
        .hdr_store
        .upsert_output_patch(
            &out_name,
            None,
            &calibration_patch(HdrMetadataMode::Manual, false),
            false,
        )
        .expect("manual");
    state
        .color_management
        .set_output_measured_primaries(out_id, Some(measured));
    assert_eq!(
        state
            .output_color_description(out_id, 2, None)
            .target_primaries,
        BT2020_PRIMARIES
    );

    state
        .hdr_store
        .upsert_output_patch(
            &out_name,
            None,
            &calibration_patch(HdrMetadataMode::AutoEdid, true),
            false,
        )
        .expect("cal");
    let hdr_cal = state.output_color_description(out_id, 2, None);
    assert_eq!(
        (hdr_cal.primaries, hdr_cal.target_primaries),
        (SurfacePrimaries::Bt2020, measured)
    );

    if let Some(out) = state.outputs.get_mut(out_id) {
        out.info.hdr_enabled = false;
    }
    let sdr_cal = state.output_color_description(out_id, 2, None);
    assert_eq!(
        (sdr_cal.primaries, sdr_cal.target_primaries),
        (SurfacePrimaries::Rec709, measured)
    );
    assert!(
        (sdr_cal.target_min_lum_nits - 0.02).abs() < 1e-5
            && (sdr_cal.target_max_lum_nits - 140.0).abs() < 1e-3
    );
}

#[test]
fn output_color_description_rejects_degenerate_edid_and_clear_restores_fallbacks() {
    let (_d, mut state, out_id, _) = make_hdr_output_ctx(&OutputHdrPatch::default());
    let out_name = state.outputs.get(out_id).expect("output").info.name.clone();
    let degenerate = EdidChromaticity {
        red: xy10(300, 300),
        green: xy10(400, 400),
        blue: xy10(500, 500),
        white: xy10(320, 337),
    };
    state
        .hdr_store
        .upsert_output_patch(
            &out_name,
            None,
            &calibration_patch(HdrMetadataMode::AutoEdid, false),
            false,
        )
        .expect("uncal");
    state
        .color_management
        .set_output_edid_primaries(out_id, Some(degenerate));
    if let Some(out) = state.outputs.get_mut(out_id) {
        out.info.hdr_enabled = false;
    }
    assert_eq!(
        state
            .output_color_description(out_id, 2, None)
            .target_primaries,
        REC709_PRIMARIES
    );

    state
        .hdr_store
        .upsert_output_patch(
            &out_name,
            None,
            &calibration_patch(HdrMetadataMode::AutoEdid, true),
            false,
        )
        .expect("cal");
    state
        .color_management
        .set_output_edid_primaries(out_id, Some(sample_edid_chromaticity()));
    state
        .color_management
        .set_output_measured_primaries(out_id, Some(sample_measured_primaries()));
    assert_eq!(
        state
            .output_color_description(out_id, 2, None)
            .target_primaries,
        sample_measured_primaries()
    );

    state.color_management.clear_output_primaries(out_id);
    assert_eq!(
        state
            .output_color_description(out_id, 2, None)
            .target_primaries,
        REC709_PRIMARIES
    );
    if let Some(out) = state.outputs.get_mut(out_id) {
        out.info.hdr_enabled = true;
    }
    assert_eq!(
        state
            .output_color_description(out_id, 2, None)
            .target_primaries,
        BT2020_PRIMARIES
    );
}

#[derive(Default)]
struct FrogClient {
    compositor: Option<WlCompositor>,
    frog: Option<u32>,
}

struct NoopObjectData;

impl ObjectData for NoopObjectData {
    fn event(
        self: Arc<Self>,
        _: &wayland_client::backend::Backend,
        _: Message<ClientObjectId, std::os::unix::io::OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        None
    }

    fn destroyed(&self, _: ClientObjectId) {}
}

delegate_dispatch!(FrogClient: [wl_registry::WlRegistry: ()] => TestDispatch);

impl HandleEvent<wl_registry::WlRegistry> for FrogClient {
    fn handle(
        &mut self,
        event: wl_registry::Event,
        (): &(),
        (reg, qh): (&wl_registry::WlRegistry, &QueueHandle<Self>),
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            if interface == "wl_compositor" {
                self.compositor = Some(reg.bind(name, version.min(6), qh, ()));
            } else if interface == "frog_color_management_factory_v1" {
                self.frog = Some(name);
            }
        }
    }
}

delegate_noop!(FrogClient: ignore WlCompositor);
delegate_noop!(FrogClient: ignore wl_surface::WlSurface);

fn bind_frog_surface(
    conn: &Connection,
    reg: &wl_registry::WlRegistry,
    frog_name: u32,
    surface: &wl_surface::WlSurface,
) -> ClientObjectId {
    let backend = conn.backend();
    let factory = backend
        .send_request(
            Message {
                sender_id: reg.id(),
                opcode: 0,
                args: [
                    Argument::Uint(frog_name),
                    Argument::Str(Some(Box::new(
                        std::ffi::CString::new("frog_color_management_factory_v1").expect("cstr"),
                    ))),
                    Argument::Uint(1),
                    Argument::NewId(ClientObjectId::null()),
                ]
                .into_iter()
                .collect(),
            },
            Some(Arc::new(NoopObjectData)),
            Some((FrogColorManagementFactoryV1::interface(), 1)),
        )
        .expect("bind frog factory");
    backend
        .send_request(
            Message {
                sender_id: factory,
                opcode: 1,
                args: [
                    Argument::Object(surface.id()),
                    Argument::NewId(ClientObjectId::null()),
                ]
                .into_iter()
                .collect(),
            },
            Some(Arc::new(NoopObjectData)),
            Some((FrogColorManagedSurface::interface(), 1)),
        )
        .expect("get frog surface")
}

fn send_frog_u32(conn: &Connection, frog_surface: &ClientObjectId, opcode: u16, value: u32) {
    let _ = conn
        .backend()
        .send_request(
            Message {
                sender_id: frog_surface.clone(),
                opcode,
                args: [Argument::Uint(value)].into_iter().collect(),
            },
            None,
            None,
        )
        .expect("send frog request");
}

#[test]
fn frog_set_render_intent_maps_perceptual_and_unknown_to_perceptual() {
    let (mut display, mut state) = make_hdr_test_state(64, 64);
    let (srv, cli) = std::os::unix::net::UnixStream::pair().expect("pair");
    display
        .handle()
        .insert_client(srv, Arc::new(ClientState::default()))
        .expect("insert");
    let conn = Connection::from_socket(cli).expect("socket");
    let mut eq = conn.new_event_queue::<FrogClient>();
    let mut client = FrogClient::default();
    let reg = conn.display().get_registry(&eq.handle(), ());
    pump_wayland_client((&mut display, &mut state), (&conn, &mut eq, &mut client), 2);

    let surf = client
        .compositor
        .clone()
        .expect("compositor")
        .create_surface(&eq.handle(), ());
    let frog_surf = bind_frog_surface(&conn, &reg, client.frog.expect("frog"), &surf);
    send_frog_u32(&conn, &frog_surf, 1, 3);

    for code in [0_u32, 1, 2, 99] {
        send_frog_u32(&conn, &frog_surf, 3, code);
        surf.commit();
        pump_wayland_client((&mut display, &mut state), (&conn, &mut eq, &mut client), 1);
        assert_eq!(
            state
                .color_management
                .first_frog_surface_description()
                .map(|d| d.render_intent),
            Some(SurfaceColorRenderIntent::Perceptual),
            "wire render_intent={code}"
        );
    }
}
