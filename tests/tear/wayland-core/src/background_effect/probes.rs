// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_compositor::background_effect::{
    MAX_BLUR_REGION_RECTS, MAX_RAW_BLUR_REGION_OPS, coalesce_rects_to_cap,
    surface_blur_rects_and_id,
};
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
use kylver_tear_support::wayland::{
    create_shm_buffer, insert_pair_client, pump_client_once, pump_server_only,
};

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
        BgProbeKind::RawRegionOpsCappedAndArcCached => {
            probe_raw_ops_capped_and_arc_cached(&mut probe, &mut app.display, &mut app.state)
        }
        BgProbeKind::SubtractSplitTailAndClientCapCoalesce => {
            probe_subtract_split_tail_and_client_cap_coalesce(
                &mut probe,
                &mut app.display,
                &mut app.state,
            )
        }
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
    if rects.as_ref() != [Rect::new(0.0, 0.0, 50.0, 40.0)] {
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

fn rect_contains(r: Rect, x: f32, y: f32) -> bool {
    x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}

fn point_covered(rects: &[Rect], x: f32, y: f32) -> bool {
    rects.iter().any(|&r| rect_contains(r, x, y))
}

fn probe_raw_ops_capped_and_arc_cached(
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
    let region = comp.create_region(&probe.qh, ());
    for i in 0..MAX_RAW_BLUR_REGION_OPS {
        let x = ((i % 32) * 2) as i32;
        let y = ((i / 32) * 2) as i32;
        region.add(x, y, 1, 1);
    }
    // Sentinel ops beyond MAX_RAW_BLUR_REGION_OPS must be truncated cleanly.
    region.add(180, 180, 10, 10);
    for i in 0..127 {
        region.add((i % 16) * 2, 140 + (i / 16) * 2, 1, 1);
    }
    effect.set_blur_region(Some(&region));
    region.destroy();
    surf.commit();
    if let Some(err) = probe.pump(display, state) {
        return Err(Failure::assert("probe-raw-cap-commit", err));
    }
    let srv_surf = server_surface_for(display, &probe.server_client, &surf)
        .ok_or_else(|| Failure::assert("probe-srv-surf", "missing server wl_surface"))?;
    let (_, r1) = surface_blur_rects_and_id(&srv_surf, (200, 200))
        .ok_or_else(|| Failure::assert("probe-raw-cap-rects", "expected cached blur rects"))?;
    if r1.len() > MAX_BLUR_REGION_RECTS {
        return Err(Failure::assert(
            "probe-raw-cap-len",
            format!("resolved len {} > {MAX_BLUR_REGION_RECTS}", r1.len()),
        ));
    }
    if point_covered(&r1, 185.0, 185.0) {
        return Err(Failure::assert(
            "probe-raw-cap-sentinel",
            "sentinel rect beyond MAX_RAW_BLUR_REGION_OPS was not capped",
        ));
    }
    let (_, r2) = surface_blur_rects_and_id(&srv_surf, (200, 200))
        .ok_or_else(|| Failure::assert("probe-raw-cap-r2", "expected cached blur rects 2"))?;
    if !Arc::ptr_eq(&r1, &r2) {
        return Err(Failure::assert(
            "probe-raw-arc-cache-hit",
            "repeated surface_blur_rects_and_id for same size did not reuse cached Arc<[Rect]>",
        ));
    }
    let (_, r3) = surface_blur_rects_and_id(&srv_surf, (180, 180))
        .ok_or_else(|| Failure::assert("probe-raw-cap-r3", "expected resized blur rects"))?;
    if Arc::ptr_eq(&r1, &r3) {
        return Err(Failure::assert(
            "probe-raw-arc-resize-refresh",
            "changing surface_size reused stale cached Arc<[Rect]>",
        ));
    }
    let (_, r4) = surface_blur_rects_and_id(&srv_surf, (180, 180))
        .ok_or_else(|| Failure::assert("probe-raw-cap-r4", "expected resized blur rects 2"))?;
    if !Arc::ptr_eq(&r3, &r4) {
        return Err(Failure::assert(
            "probe-raw-arc-resize-hit",
            "repeated resized surface_blur_rects_and_id did not reuse cached Arc<[Rect]>",
        ));
    }
    let next_region = comp.create_region(&probe.qh, ());
    next_region.add(0, 0, 24, 24);
    effect.set_blur_region(Some(&next_region));
    next_region.destroy();
    surf.commit();
    if let Some(err) = probe.pump(display, state) {
        return Err(Failure::assert("probe-raw-recommit", err));
    }
    let (_, r5) = surface_blur_rects_and_id(&srv_surf, (180, 180))
        .ok_or_else(|| Failure::assert("probe-raw-cap-r5", "expected updated blur rects"))?;
    if Arc::ptr_eq(&r4, &r5) || r5.as_ref() != [Rect::new(0.0, 0.0, 24.0, 24.0)] {
        return Err(Failure::assert(
            "probe-raw-arc-invalidate",
            format!("new commit did not invalidate cached Arc<[Rect]>: {r5:?}"),
        ));
    }
    effect.destroy();
    surf.destroy();
    let _ = probe.pump(display, state);
    Ok(())
}

fn probe_subtract_split_tail_and_client_cap_coalesce(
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
    let region = comp.create_region(&probe.qh, ());
    for i in 0..MAX_BLUR_REGION_RECTS {
        let x = ((i % 16) * 4) as i32;
        let y = ((i / 16) * 4) as i32;
        region.add(x, y, 3, 3);
    }
    region.subtract(1, 1, 1, 1);
    effect.set_blur_region(Some(&region));
    region.destroy();
    surf.commit();
    if let Some(err) = probe.pump(display, state) {
        return Err(Failure::assert("probe-split-tail-commit", err));
    }
    let srv_surf = server_surface_for(display, &probe.server_client, &surf)
        .ok_or_else(|| Failure::assert("probe-srv-surf", "missing server wl_surface"))?;
    let (_, resolved) = surface_blur_rects_and_id(&srv_surf, (200, 200))
        .ok_or_else(|| Failure::assert("probe-split-tail-rects", "expected blur rects"))?;
    if resolved.len() > MAX_BLUR_REGION_RECTS {
        return Err(Failure::assert(
            "probe-split-tail-len",
            format!("len {} > {MAX_BLUR_REGION_RECTS}", resolved.len()),
        ));
    }
    // Rect 0 corners and tail rect 127 (x=60..63, y=28..31) must remain covered.
    for (x, y, name) in [
        (0.5, 0.5, "rect0-tl"),
        (2.5, 2.5, "rect0-br"),
        (61.5, 29.5, "rect127"),
    ] {
        if !point_covered(&resolved, x, y) {
            return Err(Failure::assert(
                "probe-split-tail-missing",
                format!("{name} ({x},{y}) dropped after Subtract split"),
            ));
        }
    }
    let client_capped = coalesce_rects_to_cap(&resolved, 16);
    if client_capped.len() > 16 || !point_covered(&client_capped, 61.5, 29.5) {
        return Err(Failure::assert(
            "probe-client-cap-tail",
            format!(
                "coalesce_rects_to_cap failed: len={} tail_covered={}",
                client_capped.len(),
                point_covered(&client_capped, 61.5, 29.5)
            ),
        ));
    }
    let disjoint_24: Vec<Rect> = (0..24)
        .map(|i| Rect::new((i * 10) as f32, ((i % 3) * 12) as f32, 6.0, 6.0))
        .collect();
    let coalesced = coalesce_rects_to_cap(&disjoint_24, 16);
    if coalesced.len() > 16 {
        return Err(Failure::assert(
            "probe-coalesce-24-len",
            format!("expected <= 16 rects, got {}", coalesced.len()),
        ));
    }
    for r in &disjoint_24 {
        if !point_covered(&coalesced, r.x + r.width * 0.5, r.y + r.height * 0.5) {
            return Err(Failure::assert(
                "probe-coalesce-24-coverage",
                format!("input rect {r:?} lost coverage after coalesce_rects_to_cap"),
            ));
        }
    }
    effect.destroy();
    surf.destroy();
    let _ = probe.pump(display, state);
    Ok(())
}
