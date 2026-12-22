// SPDX-License-Identifier: MIT

use std::{os::unix::net::UnixStream, sync::Arc};

use kylver_core::Size;
use smithay::reexports::wayland_server::{Display, protocol::wl_surface::WlSurface};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_output::WlOutput,
        wl_registry::{self, WlRegistry},
        wl_shm::{Format, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface as ClientWlSurface,
    },
};
use wayland_protocols::wp::{
    color_management::v1::client::{
        wp_color_management_output_v1::{self, WpColorManagementOutputV1},
        wp_color_management_surface_feedback_v1::{self, WpColorManagementSurfaceFeedbackV1},
        wp_color_management_surface_v1::WpColorManagementSurfaceV1,
        wp_color_manager_v1::{self, Feature, Primaries, TransferFunction, WpColorManagerV1},
        wp_image_description_creator_icc_v1::WpImageDescriptionCreatorIccV1,
        wp_image_description_creator_params_v1::WpImageDescriptionCreatorParamsV1,
        wp_image_description_info_v1::{self, WpImageDescriptionInfoV1},
        wp_image_description_v1::{self, Cause as ImageDescCause, WpImageDescriptionV1},
    },
    color_representation::v1::client::{
        wp_color_representation_manager_v1::{self, WpColorRepresentationManagerV1},
        wp_color_representation_surface_v1::{
            AlphaMode, ChromaLocation, Coefficients, Range, WpColorRepresentationSurfaceV1,
        },
    },
};

use super::types::{
    SurfaceAlphaMode, SurfaceColorRange, SurfaceTransferFunction, surface_color_description,
    surface_color_representation,
};
use crate::state::{ClientState, KylverState};

#[derive(Default)]
pub(super) struct ColorClient {
    pub(super) compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    output: Option<WlOutput>,
    cm_global: Option<(u32, u32)>,
    pub(super) cm_mgr: Option<WpColorManagerV1>,
    cr_mgr: Option<WpColorRepresentationManagerV1>,
    frog_global: Option<(u32, u32)>,
    pub(super) features: Vec<u32>,
    tfs: Vec<u32>,
    primaries: Vec<u32>,
    output_changed_count: u32,
    wl_output_done_count: u32,
    pub(super) ready_ids: Vec<u64>,
    pub(super) failed_causes: Vec<u32>,
    info_events: Vec<&'static str>,
    repr_alpha_modes: Vec<u32>,
    repr_coeff_ranges: Vec<(u32, u32)>,
    preferred_changed_ids: Vec<u64>,
    bind_cm_version: u32,
}

impl Dispatch<WlRegistry, ()> for ColorClient {
    fn event(
        state: &mut Self,
        reg: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        match interface.as_str() {
            "wl_compositor" => state.compositor = Some(reg.bind(name, version.min(6), qh, ())),
            "wl_shm" => state.shm = Some(reg.bind(name, version.min(1), qh, ())),
            "wl_output" => state.output = Some(reg.bind(name, version.min(4), qh, ())),
            "wp_color_manager_v1" => {
                state.cm_global = Some((name, version));
                let target_v = if state.bind_cm_version > 0 {
                    state.bind_cm_version.min(version)
                } else {
                    version
                };
                state.cm_mgr = Some(reg.bind(name, target_v, qh, ()));
            }
            "wp_color_representation_manager_v1" => {
                state.cr_mgr = Some(reg.bind(name, version.min(1), qh, ()));
            }
            "frog_color_management_factory_v1" => {
                state.frog_global = Some((name, version));
            }
            _ => {}
        }
    }
}

impl Dispatch<WlOutput, ()> for ColorClient {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        event: wayland_client::protocol::wl_output::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wayland_client::protocol::wl_output::Event::Done) {
            state.wl_output_done_count += 1;
        }
    }
}

impl Dispatch<WpColorManagerV1, ()> for ColorClient {
    fn event(
        state: &mut Self,
        _: &WpColorManagerV1,
        event: wp_color_manager_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wp_color_manager_v1::Event::SupportedFeature { feature } => {
                state.features.push(feature.into());
            }
            wp_color_manager_v1::Event::SupportedTfNamed { tf } => {
                state.tfs.push(tf.into());
            }
            wp_color_manager_v1::Event::SupportedPrimariesNamed { primaries } => {
                state.primaries.push(primaries.into());
            }
            _ => {}
        }
    }
}

impl Dispatch<WpColorManagementOutputV1, ()> for ColorClient {
    fn event(
        state: &mut Self,
        _: &WpColorManagementOutputV1,
        event: wp_color_management_output_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(
            event,
            wp_color_management_output_v1::Event::ImageDescriptionChanged
        ) {
            state.output_changed_count += 1;
        }
    }
}

impl Dispatch<WpColorManagementSurfaceFeedbackV1, ()> for ColorClient {
    fn event(
        state: &mut Self,
        _: &WpColorManagementSurfaceFeedbackV1,
        event: wp_color_management_surface_feedback_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wp_color_management_surface_feedback_v1::Event::PreferredChanged { identity } => {
                state.preferred_changed_ids.push(u64::from(identity));
            }
            wp_color_management_surface_feedback_v1::Event::PreferredChanged2 {
                identity_hi,
                identity_lo,
            } => {
                state
                    .preferred_changed_ids
                    .push((u64::from(identity_hi) << 32) | u64::from(identity_lo));
            }
            _ => {}
        }
    }
}

impl Dispatch<WpImageDescriptionV1, ()> for ColorClient {
    fn event(
        state: &mut Self,
        _: &WpImageDescriptionV1,
        event: wp_image_description_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wp_image_description_v1::Event::Ready { identity } => {
                state.ready_ids.push(u64::from(identity));
            }
            wp_image_description_v1::Event::Ready2 {
                identity_hi,
                identity_lo,
            } => {
                state
                    .ready_ids
                    .push((u64::from(identity_hi) << 32) | u64::from(identity_lo));
            }
            wp_image_description_v1::Event::Failed { cause, .. } => {
                state.failed_causes.push(cause.into());
            }
            _ => {}
        }
    }
}

impl Dispatch<WpImageDescriptionInfoV1, ()> for ColorClient {
    fn event(
        state: &mut Self,
        _: &WpImageDescriptionInfoV1,
        event: wp_image_description_info_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let name = match event {
            wp_image_description_info_v1::Event::Primaries { .. } => "primaries",
            wp_image_description_info_v1::Event::PrimariesNamed { .. } => "primaries_named",
            wp_image_description_info_v1::Event::TfNamed { .. } => "tf_named",
            wp_image_description_info_v1::Event::TfPower { .. } => "tf_power",
            wp_image_description_info_v1::Event::Luminances { .. } => "luminances",
            wp_image_description_info_v1::Event::TargetPrimaries { .. } => "target_primaries",
            wp_image_description_info_v1::Event::TargetLuminance { .. } => "target_luminance",
            wp_image_description_info_v1::Event::TargetMaxCll { .. } => "target_max_cll",
            wp_image_description_info_v1::Event::TargetMaxFall { .. } => "target_max_fall",
            wp_image_description_info_v1::Event::Done => "done",
            _ => "other",
        };
        state.info_events.push(name);
    }
}

impl Dispatch<WpColorRepresentationManagerV1, ()> for ColorClient {
    fn event(
        state: &mut Self,
        _: &WpColorRepresentationManagerV1,
        event: wp_color_representation_manager_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wp_color_representation_manager_v1::Event::SupportedAlphaMode { alpha_mode } => {
                state.repr_alpha_modes.push(alpha_mode.into());
            }
            wp_color_representation_manager_v1::Event::SupportedCoefficientsAndRanges {
                coefficients,
                range,
            } => {
                state
                    .repr_coeff_ranges
                    .push((coefficients.into(), range.into()));
            }
            _ => {}
        }
    }
}

wayland_client::delegate_noop!(ColorClient: ignore WlCompositor);
wayland_client::delegate_noop!(ColorClient: ignore WlShm);
wayland_client::delegate_noop!(ColorClient: ignore WlShmPool);
wayland_client::delegate_noop!(ColorClient: ignore WlBuffer);
wayland_client::delegate_noop!(ColorClient: ignore ClientWlSurface);
wayland_client::delegate_noop!(ColorClient: ignore WpColorManagementSurfaceV1);
wayland_client::delegate_noop!(ColorClient: ignore WpImageDescriptionCreatorIccV1);
wayland_client::delegate_noop!(ColorClient: ignore WpImageDescriptionCreatorParamsV1);
wayland_client::delegate_noop!(ColorClient: ignore WpColorRepresentationSurfaceV1);

pub(super) fn setup_pair(
    bind_cm_version: u32,
) -> (
    Display<KylverState>,
    KylverState,
    Connection,
    EventQueue<ColorClient>,
    ColorClient,
) {
    let mut display = Display::<KylverState>::new().expect("display");
    let mut dh = display.handle();
    let mut state = KylverState::new(
        dh.clone(),
        "kylver-color-test".to_owned(),
        Size::new(1920, 1080),
        false,
        None,
        None,
        None,
    )
    .expect("state");

    let (server_sock, client_sock) = UnixStream::pair().expect("socketpair");
    dh.insert_client(server_sock, Arc::new(ClientState::default()))
        .expect("insert client");
    let conn = Connection::from_socket(client_sock).expect("client conn");
    let mut eq = conn.new_event_queue::<ColorClient>();
    let qh = eq.handle();
    let mut client = ColorClient {
        bind_cm_version,
        ..ColorClient::default()
    };
    let _ = conn.display().get_registry(&qh, ());
    flush_round(&mut display, &mut state, &mut eq, &mut client);
    flush_round(&mut display, &mut state, &mut eq, &mut client);
    (display, state, conn, eq, client)
}

pub(super) fn flush_round(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    eq: &mut EventQueue<ColorClient>,
    client: &mut ColorClient,
) {
    let _ = eq.flush();
    let _ = display.dispatch_clients(state);
    state.color_management.flush_pending_info_done();
    let _ = display.flush_clients();
    if let Some(guard) = eq.prepare_read() {
        let _ = guard.read();
    }
    let _ = eq.dispatch_pending(client);
}

#[test]
fn color_manager_v1_and_v3_version_gate_tfs_and_features() {
    let (_d1, _s1, _c1, _eq1, cl1) = setup_pair(1);
    assert!(cl1.tfs.contains(&(TransferFunction::Srgb as u32)));
    assert!(
        !cl1.tfs
            .contains(&(TransferFunction::CompoundPower24 as u32))
    );
    assert!(!cl1.tfs.contains(&(TransferFunction::Bt1886 as u32)));
    assert!(!cl1.features.contains(&(Feature::WindowsBt2100 as u32)));
    assert!(cl1.features.contains(&(Feature::WindowsScrgb as u32)));
    assert!(cl1.frog_global.is_some());
    assert_eq!(cl1.repr_alpha_modes.len(), 3);
    assert_eq!(
        cl1.repr_coeff_ranges,
        vec![
            (Coefficients::Identity as u32, Range::Full as u32),
            (Coefficients::Identity as u32, Range::Limited as u32),
        ]
    );

    let (_d3, _s3, _c3, _eq3, cl3) = setup_pair(3);
    assert!(!cl3.tfs.contains(&(TransferFunction::Srgb as u32)));
    assert!(
        cl3.tfs
            .contains(&(TransferFunction::CompoundPower24 as u32))
    );
    assert!(cl3.tfs.contains(&(TransferFunction::Bt1886 as u32)));
    assert!(cl3.features.contains(&(Feature::WindowsBt2100 as u32)));
    assert!(cl3.primaries.contains(&(Primaries::DisplayP3 as u32)));
}

#[test]
fn color_output_info_events_weak_output_inertness_and_copy_semantics() {
    let (mut display, mut state, _conn, mut eq, mut client) = setup_pair(3);
    let qh = eq.handle();
    let cm = client.cm_mgr.clone().expect("cm_mgr");
    let wl_out = client.output.clone().expect("wl_output");
    let wl_comp = client.compositor.clone().expect("compositor");
    let cr_mgr = client.cr_mgr.clone().expect("cr_mgr");

    let primary_id = state.primary_output().expect("primary").id;
    let cm_out = cm.get_output(&wl_out, &qh, ());
    let img_desc = cm_out.get_image_description(&qh, ());
    let _info = img_desc.get_information(&qh, ());
    let surf = wl_comp.create_surface(&qh, ());
    let cm_surf = cm.get_surface(&surf, &qh, ());
    let cr_surf = cr_mgr.get_surface(&surf, &qh, ());
    cr_surf.set_alpha_mode(AlphaMode::PremultipliedOptical);
    cr_surf.set_coefficients_and_range(Coefficients::Identity, Range::Limited);

    let scrgb = cm.create_windows_scrgb(&qh, ());
    flush_round(&mut display, &mut state, &mut eq, &mut client);
    cm_surf.set_image_description(&scrgb, wp_color_manager_v1::RenderIntent::Perceptual);
    scrgb.destroy(); // copy semantics: must preserve pending description
    surf.commit();
    flush_round(&mut display, &mut state, &mut eq, &mut client);

    state.notify_color_management_output_changed(primary_id);
    flush_round(&mut display, &mut state, &mut eq, &mut client);

    assert!(client.info_events.contains(&"primaries"));
    assert!(client.info_events.contains(&"tf_named"));
    assert!(client.info_events.contains(&"luminances"));
    assert!(client.info_events.contains(&"target_primaries"));
    assert!(client.info_events.contains(&"target_luminance"));
    assert_eq!(client.info_events.last(), Some(&"done"));
    assert!(client.output_changed_count >= 1);
    assert!(client.wl_output_done_count >= 1);

    let server_surf: WlSurface = {
        let client_id = state
            .color_management
            .surfaces_by_wl
            .keys()
            .next()
            .expect("surface key")
            .clone();
        let rec = state
            .color_management
            .surfaces_by_wl
            .get(&client_id)
            .expect("rec");
        let _ = rec;
        let server_client = state
            .display_handle
            .get_client(client_id.clone())
            .expect("client");
        server_client
            .object_from_protocol_id::<WlSurface>(&state.display_handle, client_id.protocol_id())
            .expect("wl_surface")
    };
    let desc = surface_color_description(&server_surf).expect("committed desc");
    assert_eq!(desc.transfer, SurfaceTransferFunction::ExtLinear);
    assert!(desc.is_windows_scrgb);
    assert_eq!(desc.max_lum_nits, 80.0);
    assert_eq!(desc.target_max_lum_nits, 10_000.0);
    let repr = surface_color_representation(&server_surf);
    assert_eq!(repr.alpha_mode, SurfaceAlphaMode::PremultipliedOptical);
    assert_eq!(repr.range, SurfaceColorRange::Limited);

    // Disable/mark output inert -> get_image_description must deliver failed(no_output).
    state.color_management.mark_output_inert(primary_id);
    let _failed_desc = cm_out.get_image_description(&qh, ());
    flush_round(&mut display, &mut state, &mut eq, &mut client);
    assert!(
        client
            .failed_causes
            .contains(&(ImageDescCause::NoOutput as u32))
    );
}

#[test]
fn color_representation_rejects_non_identity_coefficients_immediately() {
    let (mut display, mut state, conn, mut eq, mut client) = setup_pair(3);
    let qh = eq.handle();
    let wl_comp = client.compositor.clone().expect("compositor");
    let cr_mgr = client.cr_mgr.clone().expect("cr_mgr");
    let surf = wl_comp.create_surface(&qh, ());
    let cr_surf = cr_mgr.get_surface(&surf, &qh, ());
    cr_surf.set_coefficients_and_range(Coefficients::Bt709, Range::Limited);
    flush_round(&mut display, &mut state, &mut eq, &mut client);
    let err = conn.protocol_error().expect("expected error::coefficients");
    assert_eq!(err.code, 2, "error::coefficients code is 2");
}

#[test]
fn color_representation_rejects_chroma_location_on_rgb_buffer_commit() {
    let (mut display, mut state, conn, mut eq, mut client) = setup_pair(3);
    let qh = eq.handle();
    let wl_comp = client.compositor.clone().expect("compositor");
    let shm = client.shm.clone().expect("shm");
    let cr_mgr = client.cr_mgr.clone().expect("cr_mgr");
    let surf = wl_comp.create_surface(&qh, ());
    let cr_surf = cr_mgr.get_surface(&surf, &qh, ());

    let fd = rustix::fs::memfd_create("rgb-test", rustix::fs::MemfdFlags::CLOEXEC).expect("memfd");
    rustix::fs::ftruncate(&fd, 4).expect("truncate");
    use std::os::fd::AsFd;
    let pool = shm.create_pool(fd.as_fd(), 4, &qh, ());
    let buf = pool.create_buffer(0, 1, 1, 4, Format::Argb8888, &qh, ());
    cr_surf.set_chroma_location(ChromaLocation::Type0);
    surf.attach(Some(&buf), 0, 0);
    surf.commit();
    flush_round(&mut display, &mut state, &mut eq, &mut client);
    let err = conn.protocol_error().expect("expected error::pixel_format");
    assert_eq!(err.code, 3, "error::pixel_format code is 3");
}

#[test]
fn color_manager_v2_rejects_srgb_and_v1_rejects_compound_power_2_4() {
    let (mut d1, mut s1, c1, mut eq1, mut cl1) = setup_pair(1);
    let qh1 = eq1.handle();
    let creator1 = cl1
        .cm_mgr
        .clone()
        .expect("cm1")
        .create_parametric_creator(&qh1, ());
    creator1.set_tf_named(TransferFunction::CompoundPower24);
    flush_round(&mut d1, &mut s1, &mut eq1, &mut cl1);
    assert_eq!(c1.protocol_error().expect("v1 invalid_tf").code, 3);

    let (mut d2, mut s2, c2, mut eq2, mut cl2) = setup_pair(2);
    let qh2 = eq2.handle();
    let creator2 = cl2
        .cm_mgr
        .clone()
        .expect("cm2")
        .create_parametric_creator(&qh2, ());
    creator2.set_tf_named(TransferFunction::Srgb);
    flush_round(&mut d2, &mut s2, &mut eq2, &mut cl2);
    assert_eq!(c2.protocol_error().expect("v2 invalid_tf").code, 3);
}

#[test]
fn color_manager_enforces_not_ready_before_no_information_and_validates_max_fall() {
    let (mut d, mut s, conn, mut eq, mut cl) = setup_pair(3);
    let qh = eq.handle();
    let cm = cl.cm_mgr.clone().expect("cm");
    let creator = cm.create_parametric_creator(&qh, ());
    creator.set_tf_named(TransferFunction::St2084Pq);
    creator.set_primaries_named(Primaries::Bt2020);
    creator.set_max_cll(500);
    creator.set_max_fall(600);
    let _bad = creator.create(&qh, ());
    flush_round(&mut d, &mut s, &mut eq, &mut cl);
    assert_eq!(
        conn.protocol_error().expect("max_fall > max_cll").code,
        5,
        "error::invalid_luminance is 5"
    );

    let (mut d2, mut s2, conn2, mut eq2, mut cl2) = setup_pair(3);
    let qh2 = eq2.handle();
    let cm2 = cl2.cm_mgr.clone().expect("cm2");
    let c = cm2.create_parametric_creator(&qh2, ());
    c.set_tf_named(TransferFunction::St2084Pq);
    c.set_primaries_named(Primaries::Bt2020);
    let desc = c.create(&qh2, ());
    let _info = desc.get_information(&qh2, ());
    flush_round(&mut d2, &mut s2, &mut eq2, &mut cl2);
    let err = conn2
        .protocol_error()
        .expect("no_information on client desc");
    assert_eq!(err.code, 1, "error::no_information is 1");

    // Failed/non-ready description must raise error::not_ready (0) strictly before no_information.
    let (mut d3, mut s3, conn3, mut eq3, mut cl3) = setup_pair(3);
    let qh3 = eq3.handle();
    let primary_id = s3.primary_output().expect("primary").id;
    let cm3 = cl3.cm_mgr.clone().expect("cm3");
    let wl_out3 = cl3.output.clone().expect("wl_output3");
    let cm_out3 = cm3.get_output(&wl_out3, &qh3, ());
    flush_round(&mut d3, &mut s3, &mut eq3, &mut cl3);
    s3.color_management.mark_output_inert(primary_id);
    let failed_desc = cm_out3.get_image_description(&qh3, ());
    let _info3 = failed_desc.get_information(&qh3, ());
    flush_round(&mut d3, &mut s3, &mut eq3, &mut cl3);
    assert_eq!(
        conn3
            .protocol_error()
            .expect("not_ready on failed desc")
            .code,
        0,
        "error::not_ready is 0"
    );
}

#[test]
fn v1_and_v2_preferred_changed_ids_stay_consistent_with_get_preferred() {
    let (mut display, mut state, _c1, mut eq1, mut cl1) = setup_pair(1);
    let (server_sock2, client_sock2) = UnixStream::pair().expect("socketpair2");
    display
        .handle()
        .insert_client(server_sock2, Arc::new(ClientState::default()))
        .expect("insert client2");
    let conn2 = Connection::from_socket(client_sock2).expect("conn2");
    let mut eq2 = conn2.new_event_queue::<ColorClient>();
    let mut cl2 = ColorClient {
        bind_cm_version: 2,
        ..ColorClient::default()
    };
    let _ = conn2.display().get_registry(&eq2.handle(), ());
    flush_round(&mut display, &mut state, &mut eq1, &mut cl1);
    flush_round(&mut display, &mut state, &mut eq2, &mut cl2);
    flush_round(&mut display, &mut state, &mut eq1, &mut cl1);
    flush_round(&mut display, &mut state, &mut eq2, &mut cl2);

    let s1 = cl1
        .compositor
        .clone()
        .expect("c1")
        .create_surface(&eq1.handle(), ());
    let fb1 = cl1
        .cm_mgr
        .clone()
        .expect("cm1")
        .get_surface_feedback(&s1, &eq1.handle(), ());
    let _p1 = fb1.get_preferred(&eq1.handle(), ());
    let s2 = cl2
        .compositor
        .clone()
        .expect("c2")
        .create_surface(&eq2.handle(), ());
    let fb2 = cl2
        .cm_mgr
        .clone()
        .expect("cm2")
        .get_surface_feedback(&s2, &eq2.handle(), ());
    let _p2 = fb2.get_preferred(&eq2.handle(), ());
    flush_round(&mut display, &mut state, &mut eq1, &mut cl1);
    flush_round(&mut display, &mut state, &mut eq2, &mut cl2);

    let v1_sdr_id = *cl1.ready_ids.last().expect("v1 ready");
    let v2_sdr_id = *cl2.ready_ids.last().expect("v2 ready");
    assert_ne!(
        v1_sdr_id, v2_sdr_id,
        "v1 SrgbPiecewise and v2 CompoundPower24 must have distinct IDs"
    );

    // Clear last_preferred_id to simulate a feedback event and ensure each client gets its own TF ID.
    for rec in state.color_management.feedbacks.values_mut() {
        rec.last_preferred_id = None;
    }
    let primary_id = state.primary_output().expect("primary").id;
    state.notify_color_management_output_changed(primary_id);
    flush_round(&mut display, &mut state, &mut eq1, &mut cl1);
    flush_round(&mut display, &mut state, &mut eq2, &mut cl2);
    assert_eq!(cl1.preferred_changed_ids.last().copied(), Some(v1_sdr_id));
    assert_eq!(cl2.preferred_changed_ids.last().copied(), Some(v2_sdr_id));
}

#[test]
fn quantized_key_distinguishes_power_exponent_target_min_and_target_primaries() {
    use super::types::{BT2020_PRIMARIES, SurfaceColorDescription};
    let mut base = SurfaceColorDescription::default_sdr(true);
    base.transfer = SurfaceTransferFunction::Power(2.2);
    let mut diff_pow = base;
    diff_pow.transfer = SurfaceTransferFunction::Power(2.4);
    let mut diff_min = base;
    diff_min.target_min_lum_nits = 0.01;
    let mut diff_tp = base;
    diff_tp.target_primaries = BT2020_PRIMARIES;
    assert_ne!(base.quantized_key(), diff_pow.quantized_key());
    assert_ne!(base.quantized_key(), diff_min.quantized_key());
    assert_ne!(base.quantized_key(), diff_tp.quantized_key());
}

struct NoopFrogData;
impl wayland_client::backend::ObjectData for NoopFrogData {
    fn event(
        self: Arc<Self>,
        _: &wayland_client::backend::Backend,
        _: wayland_client::backend::protocol::Message<
            wayland_client::backend::ObjectId,
            std::os::fd::OwnedFd,
        >,
    ) -> Option<Arc<dyn wayland_client::backend::ObjectData>> {
        None
    }
    fn destroyed(&self, _: wayland_client::backend::ObjectId) {}
}

#[test]
fn frog_color_management_global_updates_shared_surface_color_description() {
    use kylver_protocol::wayland::frog_color_management::{
        frog_color_managed_surface::FrogColorManagedSurface,
        frog_color_management_factory_v1::FrogColorManagementFactoryV1,
    };
    use smithay::reexports::wayland_server::Resource;
    use wayland_client::backend::protocol::{Argument, Message};

    let (mut d, mut s, conn, mut eq, mut cl) = setup_pair(3);
    let (frog_name, frog_ver) = cl.frog_global.expect("frog global");
    assert_eq!(frog_ver, 1);

    let qh = eq.handle();
    let wl_comp = cl.compositor.clone().expect("compositor");
    let surf = wl_comp.create_surface(&qh, ());
    let reg = conn.display().get_registry(&qh, ());
    let backend = conn.backend();

    let frog_factory_id = backend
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
                    Argument::NewId(wayland_client::backend::ObjectId::null()),
                ]
                .into_iter()
                .collect(),
            },
            Some(Arc::new(NoopFrogData)),
            Some((FrogColorManagementFactoryV1::interface(), 1)),
        )
        .expect("bind frog factory");
    // get_color_managed_surface (opcode 1: object surface, new_id callback).
    let frog_surf_id = backend
        .send_request(
            Message {
                sender_id: frog_factory_id,
                opcode: 1,
                args: [
                    Argument::Object(surf.id()),
                    Argument::NewId(wayland_client::backend::ObjectId::null()),
                ]
                .into_iter()
                .collect(),
            },
            Some(Arc::new(NoopFrogData)),
            Some((FrogColorManagedSurface::interface(), 1)),
        )
        .expect("get_color_managed_surface");
    // set_known_transfer_function(st2084_pq = 3) (opcode 1).
    let _ = backend
        .send_request(
            Message {
                sender_id: frog_surf_id.clone(),
                opcode: 1,
                args: [Argument::Uint(3)].into_iter().collect(),
            },
            None,
            None,
        )
        .expect("set tf");
    // set_known_container_color_volume(rec2020 = 2) (opcode 2).
    let _ = backend
        .send_request(
            Message {
                sender_id: frog_surf_id.clone(),
                opcode: 2,
                args: [Argument::Uint(2)].into_iter().collect(),
            },
            None,
            None,
        )
        .expect("set primaries");
    // set_hdr_metadata (opcode 4: 12 uints, max_cll = 1000).
    let _ = backend
        .send_request(
            Message {
                sender_id: frog_surf_id.clone(),
                opcode: 4,
                args: [
                    Argument::Uint(35400),
                    Argument::Uint(14600),
                    Argument::Uint(8500),
                    Argument::Uint(39850),
                    Argument::Uint(6550),
                    Argument::Uint(2300),
                    Argument::Uint(15635),
                    Argument::Uint(16450),
                    Argument::Uint(1000),
                    Argument::Uint(50),
                    Argument::Uint(1000),
                    Argument::Uint(400),
                ]
                .into_iter()
                .collect(),
            },
            None,
            None,
        )
        .expect("set hdr metadata");
    surf.commit();
    flush_round(&mut d, &mut s, &mut eq, &mut cl);

    let key = s
        .color_management
        .frog_by_wl
        .keys()
        .next()
        .expect("frog surface")
        .clone();
    let server_client = s.display_handle.get_client(key.clone()).expect("client");
    let server_surf = server_client
        .object_from_protocol_id::<WlSurface>(&s.display_handle, key.protocol_id())
        .expect("wl_surface");
    let desc = surface_color_description(&server_surf).expect("frog desc committed");
    assert_eq!(desc.transfer, SurfaceTransferFunction::St2084Pq);
    assert_eq!(desc.primaries, super::types::SurfacePrimaries::Bt2020);
    assert_eq!(desc.max_cll_nits, Some(1000));

    // Switch to scrgb_linear (4) with existing max_display_mastering_luminance = 1000:
    // primary max_lum_nits must stay 80.0 while target_max_lum_nits tracks 1000.0.
    let _ = backend
        .send_request(
            Message {
                sender_id: frog_surf_id,
                opcode: 1,
                args: [Argument::Uint(4)].into_iter().collect(),
            },
            None,
            None,
        )
        .expect("set scrgb_linear tf");
    surf.commit();
    flush_round(&mut d, &mut s, &mut eq, &mut cl);
    let scrgb_desc = surface_color_description(&server_surf).expect("frog scrgb desc committed");
    assert_eq!(scrgb_desc.transfer, SurfaceTransferFunction::ExtLinear);
    assert_eq!(scrgb_desc.max_lum_nits, 80.0);
    assert_eq!(scrgb_desc.target_max_lum_nits, 1000.0);
}
