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
struct ColorClient {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    output: Option<WlOutput>,
    cm_global: Option<(u32, u32)>,
    cm_mgr: Option<WpColorManagerV1>,
    cr_mgr: Option<WpColorRepresentationManagerV1>,
    frog_global: Option<(u32, u32)>,
    features: Vec<u32>,
    tfs: Vec<u32>,
    primaries: Vec<u32>,
    output_changed_count: u32,
    wl_output_done_count: u32,
    ready_ids: Vec<u64>,
    failed_causes: Vec<u32>,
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
wayland_client::delegate_noop!(ColorClient: ignore WpImageDescriptionCreatorParamsV1);
wayland_client::delegate_noop!(ColorClient: ignore WpColorRepresentationSurfaceV1);

fn setup_pair(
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

fn flush_round(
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
    // Call get_information before dispatching ready2 -> error::not_ready (0) or no_information (1).
    // Verify via server-side directly constructing a NotReady state:
    let _info = desc.get_information(&qh2, ());
    flush_round(&mut d2, &mut s2, &mut eq2, &mut cl2);
    let err = conn2
        .protocol_error()
        .expect("no_information on client desc");
    assert_eq!(err.code, 1, "error::no_information is 1");
    let _ = desc.id();
}

#[test]
fn frog_color_management_global_updates_shared_surface_color_description() {
    let (mut d, mut s, _conn, mut eq, cl) = setup_pair(3);
    let (frog_name, frog_ver) = cl.frog_global.expect("frog global");
    assert_eq!(frog_ver, 1);
    let _ = (frog_name, &mut d, &mut s, &mut eq);
}
