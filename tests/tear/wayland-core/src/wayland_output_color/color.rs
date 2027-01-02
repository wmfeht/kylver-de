// SPDX-License-Identifier: MIT

use std::{
    collections::BTreeMap,
    ffi::CString,
    os::fd::{AsFd, OwnedFd},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use kylver_protocol::wayland::frog_color_management::{
    frog_color_managed_surface::FrogColorManagedSurface,
    frog_color_management_factory_v1::FrogColorManagementFactoryV1,
};
use moxcms::ColorProfile;
use serde::{Deserialize, Serialize};
use smithay::reexports::wayland_server::Resource;
use wayland_client::{
    Connection, EventQueue, Proxy, QueueHandle,
    backend::{
        Backend, ObjectData, ObjectId,
        protocol::{Argument, Message},
    },
    delegate_dispatch, delegate_noop,
    protocol::{
        wl_compositor::WlCompositor,
        wl_output::{self, WlOutput},
        wl_registry::{self, WlRegistry},
        wl_surface::WlSurface,
    },
};
use wayland_protocols::wp::color_management::v1::client::{
    wp_color_management_output_v1::{self, WpColorManagementOutputV1},
    wp_color_management_surface_feedback_v1::{self, WpColorManagementSurfaceFeedbackV1},
    wp_color_management_surface_v1::WpColorManagementSurfaceV1,
    wp_color_manager_v1::{Primaries, RenderIntent, TransferFunction, WpColorManagerV1},
    wp_image_description_creator_icc_v1::WpImageDescriptionCreatorIccV1,
    wp_image_description_creator_params_v1::WpImageDescriptionCreatorParamsV1,
    wp_image_description_info_v1::{self, WpImageDescriptionInfoV1},
    wp_image_description_v1::{self, WpImageDescriptionV1},
};

use super::wire::{HandleEvent, OutputRef, TestDispatch, WireServer, memfd_with_bytes};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ParametricKind {
    SdrGamma22,
    HdrPqBt2020,
    HdrHlg,
    WindowsScrgb,
    WindowsBt2100,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum IccKind {
    ValidSrgb,
    ValidDisplayP3,
    CorruptPayload,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FrogPreset {
    SrgbRec709,
    PqBt2020Hdr,
    ScrgbLinear,
}

#[derive(Default)]
struct ColorClientData {
    compositor: Option<WlCompositor>,
    cm_mgr: Option<WpColorManagerV1>,
    frog_global: Option<(u32, u32)>,
    outputs: BTreeMap<u32, (WlOutput, String)>,
    ready_ids: Vec<u64>,
    failed_causes: Vec<u32>,
    info_done_count: usize,
    output_changed_count: usize,
    preferred_changed_ids: Vec<u64>,
}

delegate_dispatch!(ColorClientData: [WlRegistry: ()] => TestDispatch);
delegate_dispatch!(ColorClientData: [WlOutput: u32] => TestDispatch);
delegate_dispatch!(ColorClientData: [WpColorManagementOutputV1: ()] => TestDispatch);
delegate_dispatch!(ColorClientData: [WpColorManagementSurfaceFeedbackV1: ()] => TestDispatch);
delegate_dispatch!(ColorClientData: [WpImageDescriptionV1: ()] => TestDispatch);
delegate_dispatch!(ColorClientData: [WpImageDescriptionInfoV1: ()] => TestDispatch);
delegate_noop!(ColorClientData: ignore WlCompositor);
delegate_noop!(ColorClientData: ignore WlSurface);
delegate_noop!(ColorClientData: ignore WpColorManagerV1);
delegate_noop!(ColorClientData: ignore WpColorManagementSurfaceV1);
delegate_noop!(ColorClientData: ignore WpImageDescriptionCreatorIccV1);
delegate_noop!(ColorClientData: ignore WpImageDescriptionCreatorParamsV1);

impl HandleEvent<WlRegistry> for ColorClientData {
    fn handle(
        &mut self,
        ev: wl_registry::Event,
        (): &(),
        (reg, qh): (&WlRegistry, &QueueHandle<Self>),
    ) {
        match ev {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => self.bind_global((reg, qh), (name, version, &interface)),
            wl_registry::Event::GlobalRemove { name } => {
                self.outputs.remove(&name);
            }
            _ => {}
        }
    }
}

impl ColorClientData {
    fn bind_global(
        &mut self,
        (reg, qh): (&WlRegistry, &QueueHandle<Self>),
        (name, version, interface): (u32, u32, &str),
    ) {
        match interface {
            "wl_compositor" => self.compositor = Some(reg.bind(name, version.min(6), qh, ())),
            "wl_output" => {
                let out = reg.bind(name, version.min(4), qh, name);
                self.outputs.insert(name, (out, String::new()));
            }
            "wp_color_manager_v1" => {
                self.cm_mgr = Some(reg.bind(name, version.min(3), qh, ()));
            }
            "frog_color_management_factory_v1" => self.frog_global = Some((name, version)),
            _ => {}
        }
    }
}

impl HandleEvent<WlOutput, u32> for ColorClientData {
    fn handle(
        &mut self,
        ev: wl_output::Event,
        global_name: &u32,
        _: (&WlOutput, &QueueHandle<Self>),
    ) {
        if let wl_output::Event::Name { name } = ev
            && let Some((_, stored)) = self.outputs.get_mut(global_name)
        {
            *stored = name;
        }
    }
}

impl HandleEvent<WpColorManagementOutputV1> for ColorClientData {
    fn handle(
        &mut self,
        ev: wp_color_management_output_v1::Event,
        (): &(),
        _: (&WpColorManagementOutputV1, &QueueHandle<Self>),
    ) {
        if matches!(
            ev,
            wp_color_management_output_v1::Event::ImageDescriptionChanged
        ) {
            self.output_changed_count += 1;
        }
    }
}

impl HandleEvent<WpColorManagementSurfaceFeedbackV1> for ColorClientData {
    fn handle(
        &mut self,
        ev: wp_color_management_surface_feedback_v1::Event,
        (): &(),
        _: (&WpColorManagementSurfaceFeedbackV1, &QueueHandle<Self>),
    ) {
        match ev {
            wp_color_management_surface_feedback_v1::Event::PreferredChanged { identity } => {
                self.preferred_changed_ids.push(u64::from(identity));
            }
            wp_color_management_surface_feedback_v1::Event::PreferredChanged2 {
                identity_hi,
                identity_lo,
            } => {
                self.preferred_changed_ids
                    .push((u64::from(identity_hi) << 32) | u64::from(identity_lo));
            }
            _ => {}
        }
    }
}

impl HandleEvent<WpImageDescriptionV1> for ColorClientData {
    fn handle(
        &mut self,
        ev: wp_image_description_v1::Event,
        (): &(),
        _: (&WpImageDescriptionV1, &QueueHandle<Self>),
    ) {
        match ev {
            wp_image_description_v1::Event::Ready { identity } => {
                self.ready_ids.push(u64::from(identity));
            }
            wp_image_description_v1::Event::Ready2 {
                identity_hi,
                identity_lo,
            } => {
                self.ready_ids
                    .push((u64::from(identity_hi) << 32) | u64::from(identity_lo));
            }
            wp_image_description_v1::Event::Failed { cause, .. } => {
                self.failed_causes.push(cause.into());
            }
            _ => {}
        }
    }
}

impl HandleEvent<WpImageDescriptionInfoV1> for ColorClientData {
    fn handle(
        &mut self,
        ev: wp_image_description_info_v1::Event,
        (): &(),
        _: (&WpImageDescriptionInfoV1, &QueueHandle<Self>),
    ) {
        if matches!(ev, wp_image_description_info_v1::Event::Done) {
            self.info_done_count += 1;
        }
    }
}

struct FrogEventCounter(Arc<AtomicUsize>);

impl ObjectData for FrogEventCounter {
    fn event(
        self: Arc<Self>,
        _: &Backend,
        msg: Message<ObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        if msg.opcode == 0 {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
        None
    }

    fn destroyed(&self, _: ObjectId) {}
}

struct NoopObjData;

impl ObjectData for NoopObjData {
    fn event(
        self: Arc<Self>,
        _: &Backend,
        _: Message<ObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        None
    }

    fn destroyed(&self, _: ObjectId) {}
}

struct ActiveSurface {
    wl: WlSurface,
    cm: WpColorManagementSurfaceV1,
    fb: WpColorManagementSurfaceFeedbackV1,
    frog_id: Option<ObjectId>,
}

struct IccProfiles {
    srgb: Vec<u8>,
    p3: Vec<u8>,
}

pub(super) struct ColorHarness {
    conn: Connection,
    registry: WlRegistry,
    queue: EventQueue<ColorClientData>,
    data: ColorClientData,
    surface: Option<ActiveSurface>,
    cm_outputs: BTreeMap<u32, WpColorManagementOutputV1>,
    frog_factory_id: Option<ObjectId>,
    frog_preferred_events: Arc<AtomicUsize>,
    profiles: IccProfiles,
}

impl ColorHarness {
    pub(super) fn connect(srv: &mut WireServer<'_>) -> Result<Self, String> {
        let srgb = ColorProfile::new_srgb()
            .encode()
            .map_err(|e| format!("encode sRGB ICC: {e:?}"))?;
        let p3 = ColorProfile::new_display_p3()
            .encode()
            .map_err(|e| format!("encode Display-P3 ICC: {e:?}"))?;
        Self::connect_with_profiles(srv, IccProfiles { srgb, p3 })
    }

    fn connect_with_profiles(
        srv: &mut WireServer<'_>,
        profiles: IccProfiles,
    ) -> Result<Self, String> {
        let conn = srv.connect_client()?;
        let mut queue = conn.new_event_queue::<ColorClientData>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut data = ColorClientData::default();
        srv.pump(&conn, &mut queue, &mut data);
        if data.cm_mgr.is_none() || data.frog_global.is_none() {
            return Err("color management globals missing".to_owned());
        }
        let mut harness = Self {
            conn,
            registry,
            queue,
            data,
            surface: None,
            cm_outputs: BTreeMap::new(),
            frog_factory_id: None,
            frog_preferred_events: Arc::new(AtomicUsize::new(0)),
            profiles,
        };
        harness.ensure_surface(srv)?;
        Ok(harness)
    }

    pub(super) fn pump(&mut self, srv: &mut WireServer<'_>) {
        srv.pump(&self.conn, &mut self.queue, &mut self.data);
    }

    pub(super) fn ready_count(&self) -> usize {
        self.data.ready_ids.len()
    }

    pub(super) fn frog_events(&self) -> usize {
        self.frog_preferred_events.load(Ordering::Relaxed)
    }

    fn ensure_surface(&mut self, srv: &mut WireServer<'_>) -> Result<(), String> {
        if self.surface.is_some() {
            return Ok(());
        }
        let comp = self
            .data
            .compositor
            .clone()
            .ok_or_else(|| "wl_compositor missing".to_owned())?;
        let cm_mgr = self
            .data
            .cm_mgr
            .clone()
            .ok_or_else(|| "wp_color_manager_v1 missing".to_owned())?;
        let qh = self.queue.handle();
        let wl = comp.create_surface(&qh, ());
        let cm = cm_mgr.get_surface(&wl, &qh, ());
        let fb = cm_mgr.get_surface_feedback(&wl, &qh, ());
        self.surface = Some(ActiveSurface {
            wl,
            cm,
            fb,
            frog_id: None,
        });
        self.pump(srv);
        Ok(())
    }

    pub(super) fn apply_parametric(
        &mut self,
        srv: &mut WireServer<'_>,
        kind: ParametricKind,
    ) -> Result<(), (String, String)> {
        self.ensure_surface(srv)
            .map_err(|e| ("cm-ensure-surface".to_owned(), e))?;
        let cm_mgr = self.data.cm_mgr.clone().expect("cm_mgr");
        let qh = self.queue.handle();
        let ready_before = self.data.ready_ids.len();
        let desc = create_parametric_desc(&cm_mgr, &qh, kind);
        self.pump(srv);
        if self.data.ready_ids.len() <= ready_before {
            return Err((
                "cm-parametric-ready".to_owned(),
                format!("parametric {kind:?} did not emit ready2"),
            ));
        }
        self.attach_and_commit_desc(desc);
        self.pump(srv);
        self.check_no_protocol_error("cm-parametric-protocol-error")
    }

    pub(super) fn apply_icc(
        &mut self,
        srv: &mut WireServer<'_>,
        kind: IccKind,
    ) -> Result<(), (String, String)> {
        self.ensure_surface(srv)
            .map_err(|e| ("cm-ensure-surface".to_owned(), e))?;
        let bytes: &[u8] = match kind {
            IccKind::ValidSrgb => &self.profiles.srgb,
            IccKind::ValidDisplayP3 => &self.profiles.p3,
            IccKind::CorruptPayload => b"not-a-valid-icc-profile-payload-bytes",
        };
        let fd = memfd_with_bytes("tear-icc", bytes).map_err(|e| ("cm-icc-memfd".to_owned(), e))?;
        let ready_before = self.data.ready_ids.len();
        let failed_before = self.data.failed_causes.len();

        let cm_mgr = self.data.cm_mgr.clone().expect("cm_mgr");
        let qh = self.queue.handle();
        let creator = cm_mgr.create_icc_creator(&qh, ());
        creator.set_icc_file(fd.as_fd(), 0, u32::try_from(bytes.len()).unwrap_or(0));
        let desc = creator.create(&qh, ());
        self.pump(srv);
        self.finish_icc_desc(desc, kind, (ready_before, failed_before))?;
        self.pump(srv);
        self.check_no_protocol_error("cm-icc-protocol-error")
    }

    fn finish_icc_desc(
        &self,
        desc: WpImageDescriptionV1,
        kind: IccKind,
        (ready_before, failed_before): (usize, usize),
    ) -> Result<(), (String, String)> {
        if matches!(kind, IccKind::CorruptPayload) {
            if self.data.failed_causes.len() <= failed_before {
                return Err((
                    "cm-icc-corrupt-fails".to_owned(),
                    "corrupt ICC payload did not emit failed".to_owned(),
                ));
            }
            desc.destroy();
            return Ok(());
        }
        if self.data.ready_ids.len() <= ready_before {
            return Err((
                "cm-icc-valid-ready".to_owned(),
                format!("valid ICC {kind:?} did not emit ready2"),
            ));
        }
        self.attach_and_commit_desc(desc);
        Ok(())
    }

    fn attach_and_commit_desc(&self, desc: WpImageDescriptionV1) {
        if let Some(surf) = self.surface.as_ref() {
            surf.cm
                .set_image_description(&desc, RenderIntent::Perceptual);
            desc.destroy();
            surf.wl.commit();
        }
    }

    pub(super) fn query_output_and_preferred(
        &mut self,
        srv: &mut WireServer<'_>,
        out: OutputRef,
    ) -> Result<(), (String, String)> {
        self.pump(srv);
        self.ensure_surface(srv)
            .map_err(|e| ("cm-ensure-surface".to_owned(), e))?;
        self.cm_outputs
            .retain(|global_name, _| self.data.outputs.contains_key(global_name));
        let Some((global_name, wl_out)) = self.find_output(out.name) else {
            return Ok(());
        };
        let cm_out = self.get_or_bind_cm_output(global_name, &wl_out);
        let counts_before = (self.data.ready_ids.len(), self.data.info_done_count);
        self.run_output_info_round(srv, &cm_out);
        self.verify_output_info_completed(srv, out, counts_before)?;
        srv.state.notify_color_management_output_changed(out.id);
        self.pump(srv);
        self.check_no_protocol_error("cm-output-protocol-error")
    }

    fn find_output(&self, name: &str) -> Option<(u32, WlOutput)> {
        self.data
            .outputs
            .iter()
            .find(|(_, (_, n))| n == name)
            .map(|(&g, (o, _))| (g, o.clone()))
    }

    fn get_or_bind_cm_output(
        &mut self,
        global: u32,
        wl_out: &WlOutput,
    ) -> WpColorManagementOutputV1 {
        let cm_mgr = self.data.cm_mgr.clone().expect("cm_mgr");
        let qh = self.queue.handle();
        self.cm_outputs
            .entry(global)
            .or_insert_with(|| cm_mgr.get_output(wl_out, &qh, ()))
            .clone()
    }

    fn run_output_info_round(
        &mut self,
        srv: &mut WireServer<'_>,
        cm_out: &WpColorManagementOutputV1,
    ) {
        let qh = self.queue.handle();
        let ready_before = self.data.ready_ids.len();
        let out_desc = cm_out.get_image_description(&qh, ());
        self.pump(srv);
        if self.data.ready_ids.len() > ready_before {
            let _info = out_desc.get_information(&qh, ());
        }
        if let Some(surf) = self.surface.as_ref() {
            let pref = surf.fb.get_preferred(&qh, ());
            pref.destroy();
        }
        self.pump(srv);
        out_desc.destroy();
        self.pump(srv);
    }

    fn verify_output_info_completed(
        &self,
        srv: &WireServer<'_>,
        out: OutputRef,
        (ready_before, info_before): (usize, usize),
    ) -> Result<(), (String, String)> {
        let independent = srv
            .state
            .outputs
            .get(out.id)
            .is_some_and(|m| m.is_independent());
        let completed =
            self.data.ready_ids.len() > ready_before && self.data.info_done_count > info_before;
        if independent && !completed {
            return Err((
                "cm-output-info-done".to_owned(),
                format!(
                    "output {} get_image_description/get_information incomplete",
                    out.name
                ),
            ));
        }
        Ok(())
    }

    pub(super) fn apply_frog(
        &mut self,
        srv: &mut WireServer<'_>,
        preset: FrogPreset,
    ) -> Result<(), (String, String)> {
        self.ensure_surface(srv)
            .map_err(|e| ("frog-ensure-surface".to_owned(), e))?;
        let frog_surf_id = self
            .ensure_frog_surface(srv)
            .map_err(|e| ("frog-bind".to_owned(), e))?;
        send_frog_preset(&self.conn.backend(), frog_surf_id, preset)?;
        if let Some(surf) = self.surface.as_ref() {
            surf.wl.commit();
        }
        self.pump(srv);
        self.check_no_protocol_error("frog-protocol-error")
    }

    fn bind_frog_factory(&mut self) -> Result<ObjectId, String> {
        if let Some(id) = self.frog_factory_id.clone() {
            return Ok(id);
        }
        let (name, _) = self
            .data
            .frog_global
            .ok_or_else(|| "frog_color_management_factory_v1 missing".to_owned())?;
        let iface = CString::new("frog_color_management_factory_v1").map_err(|e| e.to_string())?;
        let id = self
            .conn
            .backend()
            .send_request(
                Message {
                    sender_id: self.registry.id(),
                    opcode: 0,
                    args: vec![
                        Argument::Uint(name),
                        Argument::Str(Some(Box::new(iface))),
                        Argument::Uint(1),
                        Argument::NewId(ObjectId::null()),
                    ]
                    .into(),
                },
                Some(Arc::new(NoopObjData)),
                Some((FrogColorManagementFactoryV1::interface(), 1)),
            )
            .map_err(|e| format!("bind frog factory: {e}"))?;
        self.frog_factory_id = Some(id.clone());
        Ok(id)
    }

    fn ensure_frog_surface(&mut self, srv: &mut WireServer<'_>) -> Result<ObjectId, String> {
        if let Some(id) = self.surface.as_ref().and_then(|s| s.frog_id.clone()) {
            return Ok(id);
        }
        let factory_id = self.bind_frog_factory()?;
        let wl_id = self
            .surface
            .as_ref()
            .ok_or_else(|| "missing surface".to_owned())?
            .wl
            .id();
        let before = self.frog_events();
        let frog_surf_id = self
            .conn
            .backend()
            .send_request(
                Message {
                    sender_id: factory_id,
                    opcode: 1,
                    args: vec![Argument::Object(wl_id), Argument::NewId(ObjectId::null())].into(),
                },
                Some(Arc::new(FrogEventCounter(Arc::clone(
                    &self.frog_preferred_events,
                )))),
                Some((FrogColorManagedSurface::interface(), 1)),
            )
            .map_err(|e| format!("get_color_managed_surface: {e}"))?;
        if let Some(surf) = self.surface.as_mut() {
            surf.frog_id = Some(frog_surf_id.clone());
        }
        self.pump(srv);
        if self.frog_events() <= before {
            return Err("frog surface did not emit initial preferred_metadata".to_owned());
        }
        Ok(frog_surf_id)
    }

    pub(super) fn destroy_surface(
        &mut self,
        srv: &mut WireServer<'_>,
    ) -> Result<(), (String, String)> {
        if let Some(surf) = self.surface.take() {
            if let Some(frog_id) = surf.frog_id {
                let _ = send_raw(&self.conn.backend(), frog_id, 0, Vec::new());
            }
            surf.fb.destroy();
            surf.cm.destroy();
            surf.wl.destroy();
            self.pump(srv);
        }
        self.check_no_protocol_error("cm-destroy-surface-error")
    }

    pub(super) fn reconnect_client(
        &mut self,
        srv: &mut WireServer<'_>,
    ) -> Result<(), (String, String)> {
        let profiles = IccProfiles {
            srgb: self.profiles.srgb.clone(),
            p3: self.profiles.p3.clone(),
        };
        let fresh = Self::connect_with_profiles(srv, profiles)
            .map_err(|e| ("cm-reconnect".to_owned(), e))?;
        let old = std::mem::replace(self, fresh);
        drop(old);
        srv.dispatch();
        self.pump(srv);
        self.check_no_protocol_error("cm-reconnect-protocol-error")
    }

    fn check_no_protocol_error(&self, label: &str) -> Result<(), (String, String)> {
        if let Some(err) = self.conn.protocol_error() {
            return Err((label.to_owned(), format!("{err:?}")));
        }
        Ok(())
    }
}

fn send_frog_preset(
    backend: &Backend,
    frog_surf_id: ObjectId,
    preset: FrogPreset,
) -> Result<(), (String, String)> {
    let (tf, primaries) = match preset {
        FrogPreset::SrgbRec709 => (1u32, 1u32),
        FrogPreset::PqBt2020Hdr => (3u32, 2u32),
        FrogPreset::ScrgbLinear => (4u32, 1u32),
    };
    send_raw(backend, frog_surf_id.clone(), 1, vec![Argument::Uint(tf)])?;
    send_raw(
        backend,
        frog_surf_id.clone(),
        2,
        vec![Argument::Uint(primaries)],
    )?;
    if preset == FrogPreset::PqBt2020Hdr {
        let hdr_args: Vec<_> = [
            35400, 14600, 8500, 39850, 6550, 2300, 15635, 16450, 1000, 50, 1000, 400,
        ]
        .into_iter()
        .map(Argument::Uint)
        .collect();
        send_raw(backend, frog_surf_id, 4, hdr_args)?;
    }
    Ok(())
}

fn create_parametric_desc(
    cm_mgr: &WpColorManagerV1,
    qh: &QueueHandle<ColorClientData>,
    kind: ParametricKind,
) -> WpImageDescriptionV1 {
    match kind {
        ParametricKind::WindowsScrgb => cm_mgr.create_windows_scrgb(qh, ()),
        ParametricKind::WindowsBt2100 => cm_mgr.create_windows_bt2100(qh, ()),
        ParametricKind::SdrGamma22 => {
            let c = cm_mgr.create_parametric_creator(qh, ());
            c.set_tf_named(TransferFunction::Gamma22);
            c.set_primaries_named(Primaries::Srgb);
            c.create(qh, ())
        }
        ParametricKind::HdrPqBt2020 => {
            let c = cm_mgr.create_parametric_creator(qh, ());
            c.set_tf_named(TransferFunction::St2084Pq);
            c.set_primaries_named(Primaries::Bt2020);
            c.set_max_cll(1000);
            c.set_max_fall(400);
            c.create(qh, ())
        }
        ParametricKind::HdrHlg => {
            let c = cm_mgr.create_parametric_creator(qh, ());
            c.set_tf_named(TransferFunction::Hlg);
            c.set_primaries_named(Primaries::DisplayP3);
            c.create(qh, ())
        }
    }
}

fn send_raw(
    backend: &Backend,
    sender_id: ObjectId,
    opcode: u16,
    args: Vec<Argument<ObjectId, std::os::fd::RawFd>>,
) -> Result<(), (String, String)> {
    backend
        .send_request(
            Message {
                sender_id,
                opcode,
                args: args.into(),
            },
            None,
            None,
        )
        .map(|_| ())
        .map_err(|e| ("frog-send".to_owned(), format!("{e}")))
}
