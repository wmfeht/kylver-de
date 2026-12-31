// SPDX-License-Identifier: MIT

use kylver_compositor::background_effect::surface_blur_rects_and_id;
use kylver_compositor::state::{ClientState, KylverState};
use kylver_core::Rect;
use smithay::reexports::wayland_server::{Client, Display};
use tear_host::Failure;
use wayland_client::Proxy;
use wayland_protocols::ext::background_effect::v1::client::{
    ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1,
    ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1,
};

use super::client::{BgClientData, server_surface_for};
use super::{BackgroundEffectApp, BgProbeKind};
use crate::wl_pump::{create_shm_buffer, insert_pair_client, pump_client_once, pump_server_only};

struct IsolatedProbe {
    server_client: Client,
    conn: wayland_client::Connection,
    registry: wayland_client::protocol::wl_registry::WlRegistry,
    queue: wayland_client::EventQueue<BgClientData>,
    qh: wayland_client::QueueHandle<BgClientData>,
    data: BgClientData,
}

impl IsolatedProbe {
    fn connect(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) -> Result<Self, Failure> {
        let (server_client, conn) = insert_pair_client(display, ClientState::default())?;
        let queue = conn.new_event_queue::<BgClientData>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut probe = Self {
            server_client,
            conn,
            registry,
            queue,
            qh,
            data: BgClientData::default(),
        };
        let _ = probe.pump(display, state);
        Ok(probe)
    }

    fn pump(
        &mut self,
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) -> Option<String> {
        for _ in 0..8 {
            let _ = self.conn.flush();
            pump_server_only(display, state);
            if let Some(err) = pump_client_once(&self.conn, &mut self.queue, &mut self.data) {
                return Some(err);
            }
        }
        self.conn.protocol_error().map(|e| format!("{e:?}"))
    }

    fn bind_extra_mgr(&self, tag: u32) -> Result<ExtBackgroundEffectManagerV1, Failure> {
        let (name, version) = self
            .data
            .bg_global
            .ok_or_else(|| Failure::assert("probe-bg-global", "missing bg_global"))?;
        let mgr = self.registry.bind(name, version.min(1), &self.qh, tag);
        Ok(mgr)
    }
}

pub fn run_probe(app: &mut BackgroundEffectApp, kind: BgProbeKind) -> Result<(), Failure> {
    let mut probe = IsolatedProbe::connect(&mut app.display, &mut app.state)?;
    match kind {
        BgProbeKind::BackgroundEffectExists => {
            probe_duplicate_effect(&mut probe, &mut app.display, &mut app.state, false)
        }
        BgProbeKind::BackgroundEffectExistsCrossManager => {
            probe_duplicate_effect(&mut probe, &mut app.display, &mut app.state, true)
        }
        BgProbeKind::SurfaceDestroyedWithRegion => {
            probe_surface_destroyed(&mut probe, &mut app.display, &mut app.state, true)
        }
        BgProbeKind::SurfaceDestroyedWithNone => {
            probe_surface_destroyed(&mut probe, &mut app.display, &mut app.state, false)
        }
        BgProbeKind::InertDestroyAfterSurfaceDestroy => {
            probe_inert_destroy(&mut probe, &mut app.display, &mut app.state)
        }
        BgProbeKind::ManagerDestroyKeepsEffectAlive => probe_manager_destroy_keeps_effect(
            &mut probe,
            &mut app.display,
            &mut app.state,
            app.theme.expected_capability(),
        ),
    }
}

fn require_protocol_error(
    label: &str,
    err: Option<String>,
    expected_code: u32,
    expected_iface: &str,
) -> Result<(), Failure> {
    let Some(msg) = err else {
        return Err(Failure::assert(
            label,
            format!("expected protocol error {expected_iface} code {expected_code}, got None"),
        ));
    };
    let needle_code = format!("code: {expected_code}");
    if !msg.contains(&needle_code) || !msg.contains(expected_iface) {
        return Err(Failure::assert(
            label,
            format!("expected {expected_iface} ({needle_code}), got: {msg}"),
        ));
    }
    Ok(())
}

fn probe_duplicate_effect(
    probe: &mut IsolatedProbe,
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    cross_manager: bool,
) -> Result<(), Failure> {
    let comp = probe
        .data
        .compositor
        .clone()
        .ok_or_else(|| Failure::assert("probe-comp", "missing wl_compositor"))?;
    let mgr1 = probe
        .data
        .bg_mgr
        .clone()
        .ok_or_else(|| Failure::assert("probe-mgr", "missing bg_mgr"))?;
    let mgr2 = if cross_manager {
        probe.bind_extra_mgr(9)?
    } else {
        mgr1.clone()
    };
    let surf = comp.create_surface(&probe.qh, ());
    let _e1: ExtBackgroundEffectSurfaceV1 = mgr1.get_background_effect(&surf, &probe.qh, ());
    let _ = probe.pump(display, state);
    let _e2: ExtBackgroundEffectSurfaceV1 = mgr2.get_background_effect(&surf, &probe.qh, ());
    let err = probe.pump(display, state);
    let label = if cross_manager {
        "probe-exists-cross-mgr"
    } else {
        "probe-exists"
    };
    require_protocol_error(label, err, 0, "ext_background_effect_manager_v1")
}

fn probe_surface_destroyed(
    probe: &mut IsolatedProbe,
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    with_region: bool,
) -> Result<(), Failure> {
    let comp = probe
        .data
        .compositor
        .clone()
        .ok_or_else(|| Failure::assert("probe-comp", "missing wl_compositor"))?;
    let mgr = probe
        .data
        .bg_mgr
        .clone()
        .ok_or_else(|| Failure::assert("probe-mgr", "missing bg_mgr"))?;
    let surf = comp.create_surface(&probe.qh, ());
    let effect = mgr.get_background_effect(&surf, &probe.qh, ());
    let _ = probe.pump(display, state);
    surf.destroy();
    let _ = probe.pump(display, state);
    if with_region {
        let region = comp.create_region(&probe.qh, ());
        region.add(0, 0, 20, 20);
        effect.set_blur_region(Some(&region));
        region.destroy();
    } else {
        effect.set_blur_region(None);
    }
    let err = probe.pump(display, state);
    let label = if with_region {
        "probe-surf-destroyed-some"
    } else {
        "probe-surf-destroyed-none"
    };
    require_protocol_error(label, err, 0, "ext_background_effect_surface_v1")
}

fn probe_inert_destroy(
    probe: &mut IsolatedProbe,
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> Result<(), Failure> {
    let comp = probe
        .data
        .compositor
        .clone()
        .ok_or_else(|| Failure::assert("probe-comp", "missing wl_compositor"))?;
    let mgr = probe
        .data
        .bg_mgr
        .clone()
        .ok_or_else(|| Failure::assert("probe-mgr", "missing bg_mgr"))?;
    let surf = comp.create_surface(&probe.qh, ());
    let effect = mgr.get_background_effect(&surf, &probe.qh, ());
    let _ = probe.pump(display, state);
    surf.destroy();
    let _ = probe.pump(display, state);
    effect.destroy();
    if let Some(err) = probe.pump(display, state) {
        return Err(Failure::assert(
            "probe-inert-destroy",
            format!("expected inert destroy after surface destroy, got: {err}"),
        ));
    }
    Ok(())
}

fn probe_manager_destroy_keeps_effect(
    probe: &mut IsolatedProbe,
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    expected_cap: wayland_protocols::ext::background_effect::v1::client::ext_background_effect_manager_v1::Capability,
) -> Result<(), Failure> {
    let comp = probe
        .data
        .compositor
        .clone()
        .ok_or_else(|| Failure::assert("probe-comp", "missing wl_compositor"))?;
    let shm = probe
        .data
        .shm
        .clone()
        .ok_or_else(|| Failure::assert("probe-shm", "missing wl_shm"))?;
    let mgr2 = probe.bind_extra_mgr(42)?;
    let _ = probe.pump(display, state);
    if probe.data.mgr_caps.get(&42) != Some(&vec![expected_cap]) {
        return Err(Failure::assert(
            "probe-mgr2-cap",
            format!(
                "expected extra mgr cap {expected_cap:?}, got {:?}",
                probe.data.mgr_caps.get(&42)
            ),
        ));
    }
    let surf = comp.create_surface(&probe.qh, ());
    let buf = create_shm_buffer(&shm, &probe.qh, 100, 80)?;
    surf.attach(Some(&buf.buffer), 0, 0);
    let effect = mgr2.get_background_effect(&surf, &probe.qh, ());
    if let Some(err) = probe.pump(display, state) {
        return Err(Failure::assert("probe-mgr2-get", err));
    }
    mgr2.destroy();
    if let Some(err) = probe.pump(display, state) {
        return Err(Failure::assert("probe-mgr2-destroy", err));
    }
    let region = comp.create_region(&probe.qh, ());
    region.add(0, 0, 50, 40);
    effect.set_blur_region(Some(&region));
    region.destroy();
    surf.commit();
    if let Some(err) = probe.pump(display, state) {
        return Err(Failure::assert("probe-mgr2-commit", err));
    }
    let srv_surf = server_surface_for(display, &probe.server_client, &surf)
        .ok_or_else(|| Failure::assert("probe-srv-surf", "missing server wl_surface"))?;
    let (_, rects) = surface_blur_rects_and_id(&srv_surf, (100, 80)).ok_or_else(|| {
        Failure::assert("probe-mgr2-blur", "effect cleared after manager destroy")
    })?;
    if rects != vec![Rect::new(0.0, 0.0, 50.0, 40.0)] {
        return Err(Failure::assert(
            "probe-mgr2-rects",
            format!("unexpected rects after manager destroy: {rects:?}"),
        ));
    }
    effect.destroy();
    surf.commit();
    if let Some(err) = probe.pump(display, state) {
        return Err(Failure::assert("probe-mgr2-fx-destroy", err));
    }
    if surface_blur_rects_and_id(&srv_surf, (100, 80)).is_some() {
        return Err(Failure::assert(
            "probe-mgr2-clear",
            "expected blur cleared on commit after effect destroy",
        ));
    }
    let _ = surf.id();
    buf.destroy();
    surf.destroy();
    let _ = probe.pump(display, state);
    Ok(())
}
