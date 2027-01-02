// SPDX-License-Identifier: MIT

use kylver_compositor::alpha_modifier::surface_alpha_multiplier;
use kylver_compositor::backend::scene::layer_tree_blocker_opacity;
use kylver_compositor::state::{ClientState, KylverState};
use smithay::reexports::wayland_server::{Client, Display};
use tear_host::Failure;
use wayland_protocols::wp::alpha_modifier::v1::client::{
    wp_alpha_modifier_surface_v1::WpAlphaModifierSurfaceV1, wp_alpha_modifier_v1::WpAlphaModifierV1,
};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;

use super::client::{AlphaClientData, expected_multiplier_f32, server_surface_for};
use super::{AlphaModifierApp, AlphaProbeKind};
use kylver_tear_support::wayland::{
    create_shm_buffer, insert_pair_client, pump_client_once, pump_server_only,
};

struct IsolatedProbe {
    server_client: Client,
    conn: wayland_client::Connection,
    registry: wayland_client::protocol::wl_registry::WlRegistry,
    queue: wayland_client::EventQueue<AlphaClientData>,
    qh: wayland_client::QueueHandle<AlphaClientData>,
    data: AlphaClientData,
}

impl IsolatedProbe {
    fn connect(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) -> Result<Self, Failure> {
        let (server_client, conn) = insert_pair_client(display, ClientState::default())?;
        let queue = conn.new_event_queue::<AlphaClientData>();
        let qh = queue.handle();
        let registry = conn.display().get_registry(&qh, ());
        let mut probe = Self {
            server_client,
            conn,
            registry,
            queue,
            qh,
            data: AlphaClientData::default(),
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

    fn bind_extra_mgr(&self) -> Result<WpAlphaModifierV1, Failure> {
        let (name, version) = self
            .data
            .alpha_global
            .ok_or_else(|| Failure::assert("probe-alpha-global", "missing alpha_global"))?;
        Ok(self.registry.bind(name, version.min(1), &self.qh, ()))
    }
}

pub fn run_probe(app: &mut AlphaModifierApp, kind: AlphaProbeKind) -> Result<(), Failure> {
    let mut probe = IsolatedProbe::connect(&mut app.display, &mut app.state)?;
    match kind {
        AlphaProbeKind::AlreadyConstructed => {
            probe_duplicate_surface(&mut probe, &mut app.display, &mut app.state, false)
        }
        AlphaProbeKind::AlreadyConstructedCrossManager => {
            probe_duplicate_surface(&mut probe, &mut app.display, &mut app.state, true)
        }
        AlphaProbeKind::NoSurfaceOnSetMultiplier => {
            probe_set_multiplier_after_surface_destroy(&mut probe, &mut app.display, &mut app.state)
        }
        AlphaProbeKind::InertDestroyAfterSurfaceDestroy => {
            probe_inert_destroy(&mut probe, &mut app.display, &mut app.state)
        }
        AlphaProbeKind::ManagerDestroyKeepsObjectAlive => {
            probe_manager_destroy_keeps_object(&mut probe, &mut app.display, &mut app.state)
        }
        AlphaProbeKind::DestroyResetAndRecreateWithoutSet => {
            probe_destroy_and_recreate_without_set(&mut probe, &mut app.display, &mut app.state)
        }
        AlphaProbeKind::DestroyAndRecreateStaleSafety => {
            probe_destroy_and_recreate_stale_safety(&mut probe, &mut app.display, &mut app.state)
        }
        AlphaProbeKind::SilentDestroyOnDisconnectAfterSurfaceDestroy => {
            probe_silent_destroy_on_disconnect(probe, &mut app.display, &mut app.state)
        }
        AlphaProbeKind::LayerTreeBlockerOpacityIgnoresUnmappedSubsurface => {
            probe_layer_tree_blocker_opacity_ignores_unmapped_subsurface(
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

fn require_alpha_eq(
    label: &str,
    srv: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    expected_raw: Option<u32>,
) -> Result<(), Failure> {
    let expected = expected_multiplier_f32(expected_raw);
    let actual = surface_alpha_multiplier(srv);
    if actual.to_bits() != expected.to_bits() {
        return Err(Failure::assert(
            label,
            format!("expected alpha {expected} (raw {expected_raw:?}), got {actual}"),
        ));
    }
    Ok(())
}

fn probe_duplicate_surface(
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
        .alpha_mgr
        .clone()
        .ok_or_else(|| Failure::assert("probe-mgr", "missing alpha_mgr"))?;
    let mgr2 = if cross_manager {
        probe.bind_extra_mgr()?
    } else {
        mgr1.clone()
    };
    let surf = comp.create_surface(&probe.qh, ());
    let _a1: WpAlphaModifierSurfaceV1 = mgr1.get_surface(&surf, &probe.qh, ());
    let _ = probe.pump(display, state);
    let _a2: WpAlphaModifierSurfaceV1 = mgr2.get_surface(&surf, &probe.qh, ());
    let err = probe.pump(display, state);
    let label = if cross_manager {
        "probe-already-constructed-cross-mgr"
    } else {
        "probe-already-constructed"
    };
    require_protocol_error(label, err, 0, "wp_alpha_modifier_v1")
}

fn probe_set_multiplier_after_surface_destroy(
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
        .alpha_mgr
        .clone()
        .ok_or_else(|| Failure::assert("probe-mgr", "missing alpha_mgr"))?;
    let surf = comp.create_surface(&probe.qh, ());
    let alpha = mgr.get_surface(&surf, &probe.qh, ());
    let _ = probe.pump(display, state);
    surf.destroy();
    let _ = probe.pump(display, state);
    alpha.set_multiplier(0x8000_0000);
    let err = probe.pump(display, state);
    require_protocol_error(
        "probe-no-surface-set-multiplier",
        err,
        0,
        "wp_alpha_modifier_surface_v1",
    )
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
        .alpha_mgr
        .clone()
        .ok_or_else(|| Failure::assert("probe-mgr", "missing alpha_mgr"))?;
    let surf = comp.create_surface(&probe.qh, ());
    let alpha = mgr.get_surface(&surf, &probe.qh, ());
    let _ = probe.pump(display, state);
    surf.destroy();
    let _ = probe.pump(display, state);
    alpha.destroy();
    let err = probe.pump(display, state);
    // wayland-client removes the client-side object map entry immediately on destructor send,
    // so a server error posted inside Request::Destroy arrives with object_interface: "".
    let Some(msg) = err else {
        return Err(Failure::assert(
            "probe-inert-destroy",
            "expected protocol error code 0 (no_surface), got None",
        ));
    };
    let valid_iface =
        msg.contains("wp_alpha_modifier_surface_v1") || msg.contains("object_interface: \"\"");
    if !msg.contains("code: 0") || !valid_iface {
        return Err(Failure::assert(
            "probe-inert-destroy",
            format!("expected wp_alpha_modifier_surface_v1 no_surface (code: 0), got: {msg}"),
        ));
    }
    Ok(())
}

fn probe_manager_destroy_keeps_object(
    probe: &mut IsolatedProbe,
    display: &mut Display<KylverState>,
    state: &mut KylverState,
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
    let mgr2 = probe.bind_extra_mgr()?;
    let surf = comp.create_surface(&probe.qh, ());
    let buf = create_shm_buffer(&shm, &probe.qh, 100, 80)?;
    surf.attach(Some(&buf.buffer), 0, 0);
    let alpha = mgr2.get_surface(&surf, &probe.qh, ());
    if let Some(err) = probe.pump(display, state) {
        return Err(Failure::assert("probe-mgr2-get", err));
    }
    mgr2.destroy();
    if let Some(err) = probe.pump(display, state) {
        return Err(Failure::assert("probe-mgr2-destroy", err));
    }
    alpha.set_multiplier(0x4000_0000);
    surf.commit();
    if let Some(err) = probe.pump(display, state) {
        return Err(Failure::assert("probe-mgr2-commit", err));
    }
    let srv_surf = server_surface_for(display, &probe.server_client, &surf)
        .ok_or_else(|| Failure::assert("probe-srv-surf", "missing server wl_surface"))?;
    require_alpha_eq("probe-mgr2-alpha", &srv_surf, Some(0x4000_0000))?;
    alpha.destroy();
    surf.commit();
    if let Some(err) = probe.pump(display, state) {
        return Err(Failure::assert("probe-mgr2-alpha-destroy", err));
    }
    require_alpha_eq("probe-mgr2-reset", &srv_surf, None)?;
    buf.destroy();
    surf.destroy();
    let _ = probe.pump(display, state);
    Ok(())
}

fn probe_destroy_and_recreate_without_set(
    probe: &mut IsolatedProbe,
    display: &mut Display<KylverState>,
    state: &mut KylverState,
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
    let mgr = probe
        .data
        .alpha_mgr
        .clone()
        .ok_or_else(|| Failure::assert("probe-mgr", "missing alpha_mgr"))?;
    let surf = comp.create_surface(&probe.qh, ());
    let buf = create_shm_buffer(&shm, &probe.qh, 80, 60)?;
    surf.attach(Some(&buf.buffer), 0, 0);
    let a1 = mgr.get_surface(&surf, &probe.qh, ());
    a1.set_multiplier(0x8000_0000);
    surf.commit();
    if let Some(err) = probe.pump(display, state) {
        return Err(Failure::assert("probe-recreate-noset-init", err));
    }
    let srv_surf = server_surface_for(display, &probe.server_client, &surf)
        .ok_or_else(|| Failure::assert("probe-srv-surf", "missing server wl_surface"))?;
    require_alpha_eq("probe-recreate-noset-a1", &srv_surf, Some(0x8000_0000))?;

    a1.destroy();
    let a2 = mgr.get_surface(&surf, &probe.qh, ());
    if let Some(err) = probe.pump(display, state) {
        return Err(Failure::assert("probe-recreate-noset-swap", err));
    }
    require_alpha_eq(
        "probe-recreate-noset-precommit",
        &srv_surf,
        Some(0x8000_0000),
    )?;

    surf.commit();
    if let Some(err) = probe.pump(display, state) {
        return Err(Failure::assert("probe-recreate-noset-commit", err));
    }
    require_alpha_eq("probe-recreate-noset-reset", &srv_surf, None)?;

    a2.set_multiplier(0x4000_0000);
    surf.commit();
    if let Some(err) = probe.pump(display, state) {
        return Err(Failure::assert("probe-recreate-noset-a2-set", err));
    }
    require_alpha_eq("probe-recreate-noset-a2-val", &srv_surf, Some(0x4000_0000))?;

    a2.destroy();
    buf.destroy();
    surf.destroy();
    let _ = probe.pump(display, state);
    Ok(())
}

fn probe_destroy_and_recreate_stale_safety(
    probe: &mut IsolatedProbe,
    display: &mut Display<KylverState>,
    state: &mut KylverState,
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
    let mgr = probe
        .data
        .alpha_mgr
        .clone()
        .ok_or_else(|| Failure::assert("probe-mgr", "missing alpha_mgr"))?;
    let surf = comp.create_surface(&probe.qh, ());
    let buf = create_shm_buffer(&shm, &probe.qh, 80, 60)?;
    surf.attach(Some(&buf.buffer), 0, 0);
    let a1 = mgr.get_surface(&surf, &probe.qh, ());
    a1.set_multiplier(0x8000_0000);
    surf.commit();
    if let Some(err) = probe.pump(display, state) {
        return Err(Failure::assert("probe-stale-init", err));
    }
    let srv_surf = server_surface_for(display, &probe.server_client, &surf)
        .ok_or_else(|| Failure::assert("probe-srv-surf", "missing server wl_surface"))?;
    require_alpha_eq("probe-stale-a1", &srv_surf, Some(0x8000_0000))?;

    a1.destroy();
    let a2 = mgr.get_surface(&surf, &probe.qh, ());
    a2.set_multiplier(0x4000_0000);
    if let Some(err) = probe.pump(display, state) {
        return Err(Failure::assert("probe-stale-swap", err));
    }
    require_alpha_eq("probe-stale-precommit", &srv_surf, Some(0x8000_0000))?;

    surf.commit();
    if let Some(err) = probe.pump(display, state) {
        return Err(Failure::assert("probe-stale-commit", err));
    }
    require_alpha_eq("probe-stale-a2-applied", &srv_surf, Some(0x4000_0000))?;

    // Verify stale destruction of a1 did not clear a2's ownership marker.
    let _a3 = mgr.get_surface(&surf, &probe.qh, ());
    let err = probe.pump(display, state);
    require_protocol_error(
        "probe-stale-marker-preserved",
        err,
        0,
        "wp_alpha_modifier_v1",
    )
}

fn probe_silent_destroy_on_disconnect(
    mut probe: IsolatedProbe,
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
        .alpha_mgr
        .clone()
        .ok_or_else(|| Failure::assert("probe-mgr", "missing alpha_mgr"))?;
    let surf = comp.create_surface(&probe.qh, ());
    let alpha = mgr.get_surface(&surf, &probe.qh, ());
    let _ = probe.pump(display, state);
    surf.destroy();
    if let Some(err) = probe.pump(display, state) {
        return Err(Failure::assert(
            "probe-silent-destroy-pre-drop",
            format!("unexpected error after wl_surface.destroy: {err}"),
        ));
    }
    // Abruptly drop without sending wp_alpha_modifier_surface_v1.destroy so Dispatch::destroyed runs.
    drop(alpha);
    drop(probe);
    pump_server_only(display, state);
    pump_server_only(display, state);
    Ok(())
}

fn probe_layer_tree_blocker_opacity_ignores_unmapped_subsurface(
    probe: &mut IsolatedProbe,
    display: &mut Display<KylverState>,
    state: &mut KylverState,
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
    let subcomp = probe
        .data
        .subcompositor
        .clone()
        .ok_or_else(|| Failure::assert("probe-subcomp", "missing wl_subcompositor"))?;
    let layer_shell = probe
        .data
        .layer_shell
        .clone()
        .ok_or_else(|| Failure::assert("probe-layer-shell", "missing zwlr_layer_shell_v1"))?;
    let mgr = probe
        .data
        .alpha_mgr
        .clone()
        .ok_or_else(|| Failure::assert("probe-mgr", "missing alpha_mgr"))?;

    let root = comp.create_surface(&probe.qh, ());
    let layer = layer_shell.get_layer_surface(
        &root,
        None,
        Layer::Top,
        "tear-alpha-l1".to_owned(),
        &probe.qh,
        77,
    );
    layer.set_size(100, 32);
    root.commit();
    if let Some(err) = probe.pump(display, state) {
        return Err(Failure::assert("probe-l1-init", err));
    }
    let root_srv = server_surface_for(display, &probe.server_client, &root)
        .ok_or_else(|| Failure::assert("probe-l1-root-srv", "missing root server wl_surface"))?;
    let unmapped_op = layer_tree_blocker_opacity(state, &root_srv);
    if unmapped_op != 0 {
        return Err(Failure::assert(
            "probe-l1-unmapped-root",
            format!("expected unmapped layer root opacity 0, got {unmapped_op}"),
        ));
    }

    let root_buf = create_shm_buffer(&shm, &probe.qh, 100, 32)?;
    root.attach(Some(&root_buf.buffer), 0, 0);
    root.commit();
    if let Some(err) = probe.pump(display, state) {
        return Err(Failure::assert("probe-l1-map-root", err));
    }
    if layer_tree_blocker_opacity(state, &root_srv) != u8::MAX {
        return Err(Failure::assert(
            "probe-l1-mapped-root-opaque",
            "expected mapped layer root default opacity u8::MAX",
        ));
    }

    let child = comp.create_surface(&probe.qh, ());
    let sub = subcomp.get_subsurface(&child, &root, &probe.qh, ());
    sub.set_desync();
    let root_alpha = mgr.get_surface(&root, &probe.qh, ());
    root_alpha.set_multiplier(0);
    root.commit();
    if let Some(err) = probe.pump(display, state) {
        return Err(Failure::assert("probe-l1-root-zero", err));
    }
    let op_with_unmapped_child = layer_tree_blocker_opacity(state, &root_srv);
    if op_with_unmapped_child != 0 {
        return Err(Failure::assert(
            "probe-l1-unmapped-child-inflates",
            format!(
                "unmapped subsurface inflated root alpha=0 opacity to {op_with_unmapped_child}"
            ),
        ));
    }

    // An unmapped child with multiplier=0 must not deflate an opaque root either.
    let child_alpha = mgr.get_surface(&child, &probe.qh, ());
    child_alpha.set_multiplier(0);
    child.commit();
    root_alpha.set_multiplier(u32::MAX);
    root.commit();
    if let Some(err) = probe.pump(display, state) {
        return Err(Failure::assert("probe-l1-unmapped-child-zero", err));
    }
    let op_opaque_root = layer_tree_blocker_opacity(state, &root_srv);
    if op_opaque_root != u8::MAX {
        return Err(Failure::assert(
            "probe-l1-unmapped-child-deflates",
            format!("unmapped subsurface alpha=0 deflated root opacity to {op_opaque_root}"),
        ));
    }

    // Once the default-alpha child IS mapped, a zero-alpha root still sees a visible child.
    let child_buf = create_shm_buffer(&shm, &probe.qh, 16, 16)?;
    child_alpha.set_multiplier(u32::MAX);
    child.attach(Some(&child_buf.buffer), 0, 0);
    child.commit();
    root_alpha.set_multiplier(0);
    root.commit();
    if let Some(err) = probe.pump(display, state) {
        return Err(Failure::assert("probe-l1-mapped-child", err));
    }
    let op_with_mapped_child = layer_tree_blocker_opacity(state, &root_srv);
    if op_with_mapped_child != 1 {
        return Err(Failure::assert(
            "probe-l1-mapped-child-visible",
            format!(
                "expected mapped default-alpha child + alpha=0 root opacity 1, got {op_with_mapped_child}"
            ),
        ));
    }

    child_alpha.destroy();
    child_buf.destroy();
    sub.destroy();
    child.destroy();
    root_alpha.destroy();
    layer.destroy();
    root_buf.destroy();
    root.destroy();
    let _ = probe.pump(display, state);
    Ok(())
}
