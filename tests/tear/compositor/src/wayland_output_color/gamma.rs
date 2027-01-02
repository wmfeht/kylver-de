// SPDX-License-Identifier: MIT

use std::{
    collections::BTreeMap,
    os::fd::AsFd,
    time::{Duration, Instant},
};

use kylver_compositor::{
    gamma_control::{ColorControlArbiter, GammaLutPolicy, OutputColorPlan, PendingGammaUpdate},
    state::KylverState,
};
use kylver_core::OutputId;
use kylver_protocol::ipc::NightLightCommand;
use wayland_client::{
    Connection, EventQueue, QueueHandle, delegate_dispatch, delegate_noop,
    protocol::{
        wl_output::{self, WlOutput},
        wl_registry::{self, WlRegistry},
    },
};
use wayland_protocols_wlr::gamma_control::v1::client::{
    zwlr_gamma_control_manager_v1::ZwlrGammaControlManagerV1,
    zwlr_gamma_control_v1::{self, ZwlrGammaControlV1},
};

use super::wire::{
    GAMMA_LUT_SIZE, HandleEvent, OutputRef, TestDispatch, WireServer, memfd_with_bytes,
};

#[derive(Clone, Copy, Debug, Default)]
struct GammaEventLog {
    gamma_size: Option<u32>,
    failed: bool,
}

#[derive(Default)]
struct GammaClientData {
    manager: Option<ZwlrGammaControlManagerV1>,
    outputs: BTreeMap<u32, (WlOutput, String)>,
    logs: Vec<GammaEventLog>,
}

delegate_dispatch!(GammaClientData: [WlRegistry: ()] => TestDispatch);
delegate_dispatch!(GammaClientData: [WlOutput: u32] => TestDispatch);
delegate_dispatch!(GammaClientData: [ZwlrGammaControlV1: usize] => TestDispatch);
delegate_noop!(GammaClientData: ignore ZwlrGammaControlManagerV1);

impl HandleEvent<WlRegistry> for GammaClientData {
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

impl GammaClientData {
    fn bind_global(
        &mut self,
        (reg, qh): (&WlRegistry, &QueueHandle<Self>),
        (name, version, interface): (u32, u32, &str),
    ) {
        if interface == "zwlr_gamma_control_manager_v1" {
            self.manager = Some(reg.bind(name, version.min(1), qh, ()));
        } else if interface == "wl_output" {
            let out = reg.bind(name, version.min(4), qh, name);
            self.outputs.insert(name, (out, String::new()));
        }
    }
}

impl HandleEvent<WlOutput, u32> for GammaClientData {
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

impl HandleEvent<ZwlrGammaControlV1, usize> for GammaClientData {
    fn handle(
        &mut self,
        ev: zwlr_gamma_control_v1::Event,
        &slot: &usize,
        _: (&ZwlrGammaControlV1, &QueueHandle<Self>),
    ) {
        let Some(log) = self.logs.get_mut(slot) else {
            return;
        };
        match ev {
            zwlr_gamma_control_v1::Event::GammaSize { size } => log.gamma_size = Some(size),
            zwlr_gamma_control_v1::Event::Failed => log.failed = true,
            _ => {}
        }
    }
}

struct GammaPeer {
    conn: Connection,
    queue: EventQueue<GammaClientData>,
    data: GammaClientData,
    held: BTreeMap<OutputId, (ZwlrGammaControlV1, usize)>,
}

impl GammaPeer {
    fn connect(srv: &mut WireServer<'_>) -> Result<Self, String> {
        let conn = srv.connect_client()?;
        let mut queue = conn.new_event_queue::<GammaClientData>();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut data = GammaClientData::default();
        srv.pump(&conn, &mut queue, &mut data);
        if data.manager.is_none() {
            return Err("zwlr_gamma_control_manager_v1 was not advertised".to_owned());
        }
        Ok(Self {
            conn,
            queue,
            data,
            held: BTreeMap::new(),
        })
    }

    fn pump(&mut self, srv: &mut WireServer<'_>) {
        srv.pump(&self.conn, &mut self.queue, &mut self.data);
    }

    fn output_proxy(&self, name: &str) -> Option<WlOutput> {
        self.data
            .outputs
            .values()
            .find(|(_, stored)| stored == name)
            .map(|(out, _)| out.clone())
    }

    fn request_control(&mut self, wl_out: &WlOutput) -> (ZwlrGammaControlV1, usize) {
        let mgr = self.data.manager.clone().expect("gamma manager");
        let slot = self.data.logs.len();
        self.data.logs.push(GammaEventLog::default());
        let ctrl = mgr.get_gamma_control(wl_out, &self.queue.handle(), slot);
        (ctrl, slot)
    }
}

pub(super) struct GammaHarness {
    peers: [GammaPeer; 2],
}

impl GammaHarness {
    pub(super) fn connect(srv: &mut WireServer<'_>) -> Result<Self, String> {
        let a = GammaPeer::connect(srv)?;
        let b = GammaPeer::connect(srv)?;
        Ok(Self { peers: [a, b] })
    }

    pub(super) fn pump_all(&mut self, srv: &mut WireServer<'_>) {
        self.peers[0].pump(srv);
        self.peers[1].pump(srv);
    }

    pub(super) fn acquire(
        &mut self,
        srv: &mut WireServer<'_>,
        peer_idx: usize,
        out: OutputRef,
    ) -> Result<(), (String, String)> {
        self.pump_all(srv);
        let peer = &mut self.peers[peer_idx % 2];
        let Some(wl_out) = peer.output_proxy(out.name) else {
            return Ok(());
        };
        let should_succeed = output_is_acquirable(srv.state, out.id);
        let (ctrl, slot) = peer.request_control(&wl_out);
        peer.pump(srv);

        let log = peer.data.logs[slot];
        if should_succeed {
            verify_granted(srv.state, out.id, log)?;
            peer.held.insert(out.id, (ctrl, slot));
        } else {
            verify_rejected(log)?;
            ctrl.destroy();
            peer.pump(srv);
        }
        Ok(())
    }

    pub(super) fn upload_valid_lut(
        &mut self,
        srv: &mut WireServer<'_>,
        peer_idx: usize,
        output_id: OutputId,
    ) -> Result<(), (String, String)> {
        self.pump_all(srv);
        let peer = &mut self.peers[peer_idx % 2];
        let Some((ctrl, slot)) = peer.held.get(&output_id).cloned() else {
            return Ok(());
        };
        if peer.data.logs[slot].failed {
            peer.held.remove(&output_id);
            return Ok(());
        }
        let fd = memfd_with_bytes("tear-gamma-lut", &valid_lut_bytes(GAMMA_LUT_SIZE as usize))
            .map_err(|e| ("gamma-memfd".to_owned(), e))?;
        ctrl.set_gamma(fd.as_fd());
        peer.pump(srv);
        if let Some(err) = peer.conn.protocol_error() {
            return Err(("gamma-valid-lut-error".to_owned(), format!("{err:?}")));
        }
        if !srv.state.gamma_control.has_active_lut(output_id) {
            return Err((
                "gamma-lut-active".to_owned(),
                format!("valid LUT upload did not activate LUT for {output_id:?}"),
            ));
        }
        verify_color_arbiter(srv.state, output_id)
    }

    pub(super) fn probe_mismatched_lut(
        &mut self,
        srv: &mut WireServer<'_>,
        out: OutputRef,
    ) -> Result<(), (String, String)> {
        self.pump_all(srv);
        if !output_is_acquirable(srv.state, out.id) {
            return Ok(());
        }
        let mut probe = GammaPeer::connect(srv).map_err(|e| ("probe-connect".to_owned(), e))?;
        let Some(wl_out) = probe.output_proxy(out.name) else {
            return Ok(());
        };
        let (ctrl, _) = probe.request_control(&wl_out);
        probe.pump(srv);

        let bad_fd = memfd_with_bytes("tear-bad-gamma", &[0u8; 64])
            .map_err(|e| ("bad-gamma-memfd".to_owned(), e))?;
        ctrl.set_gamma(bad_fd.as_fd());
        probe.pump(srv);
        verify_invalid_gamma_error(&probe)?;
        drop(probe);
        srv.dispatch();
        if srv.state.gamma_control.has_owner(out.id) {
            return Err((
                "gamma-disconnect-releases".to_owned(),
                "disconnected probe still holds exclusive gamma ownership".to_owned(),
            ));
        }
        Ok(())
    }

    pub(super) fn release(
        &mut self,
        srv: &mut WireServer<'_>,
        peer_idx: usize,
        output_id: OutputId,
    ) -> Result<(), (String, String)> {
        self.pump_all(srv);
        let peer = &mut self.peers[peer_idx % 2];
        let Some((ctrl, slot)) = peer.held.remove(&output_id) else {
            return Ok(());
        };
        let was_active = !peer.data.logs[slot].failed;
        ctrl.destroy();
        peer.pump(srv);
        if was_active {
            verify_released(srv.state, output_id)?;
        }
        verify_color_arbiter(srv.state, output_id)
    }

    pub(super) fn disconnect_and_reconnect(
        &mut self,
        srv: &mut WireServer<'_>,
        peer_idx: usize,
    ) -> Result<(), (String, String)> {
        let idx = peer_idx % 2;
        let held_outputs: Vec<OutputId> = self.peers[idx].held.keys().copied().collect();
        let replacement = GammaPeer::connect(srv).map_err(|e| ("gamma-reconnect".to_owned(), e))?;
        let old = std::mem::replace(&mut self.peers[idx], replacement);
        drop(old);
        srv.dispatch();
        for oid in held_outputs {
            if srv.state.gamma_control.has_owner(oid) {
                return Err((
                    "gamma-drop-releases-owner".to_owned(),
                    format!("dropping gamma holder kept owner active for {oid:?}"),
                ));
            }
        }
        Ok(())
    }

    pub(super) fn set_night_light(
        &self,
        state: &mut KylverState,
        (enabled, kelvin): (bool, u32),
        outputs: [OutputId; 2],
    ) -> Result<(), (String, String)> {
        let _ = state
            .apply_night_light_command(NightLightCommand::Set {
                temperature_k: Some(kelvin),
                mode: Some("manual".to_owned()),
                start_minute: None,
                end_minute: None,
                latitude_deg: None,
                longitude_deg: None,
                transition_mins: None,
            })
            .map_err(|e| ("night-light-set".to_owned(), e))?;
        let cmd = if enabled {
            NightLightCommand::On
        } else {
            NightLightCommand::Off
        };
        let _ = state
            .apply_night_light_command(cmd)
            .map_err(|e| ("night-light-toggle".to_owned(), e))?;
        let _ = state
            .night_light
            .tick_at(Instant::now() + Duration::from_secs(5), 0, 0);
        for oid in outputs {
            verify_color_arbiter(state, oid)?;
        }
        Ok(())
    }

    pub(super) fn set_output_hdr(
        &mut self,
        srv: &mut WireServer<'_>,
        output_id: OutputId,
        enabled: bool,
    ) -> Result<(), (String, String)> {
        srv.state.set_output_hdr_active(output_id, enabled);
        if let Some(managed) = srv.state.outputs.get_mut(output_id) {
            managed.info.hdr_enabled = enabled;
        }
        srv.state.notify_color_management_output_changed(output_id);
        self.pump_all(srv);
        if enabled {
            verify_hdr_revoked_gamma(srv.state, output_id)?;
        }
        verify_color_arbiter(srv.state, output_id)
    }
}

fn output_is_acquirable(state: &KylverState, output_id: OutputId) -> bool {
    let independent = state
        .outputs
        .get(output_id)
        .is_some_and(|m| m.is_independent());
    independent
        && !state.gamma_control.has_owner(output_id)
        && !state.gamma_control.is_output_hdr_active(output_id)
}

fn verify_granted(
    state: &KylverState,
    output_id: OutputId,
    log: GammaEventLog,
) -> Result<(), (String, String)> {
    if log.failed || log.gamma_size != Some(GAMMA_LUT_SIZE) {
        return Err((
            "gamma-acquire-succeeds".to_owned(),
            format!("expected gamma_size({GAMMA_LUT_SIZE}), got {log:?}"),
        ));
    }
    if !state.gamma_control.has_owner(output_id) {
        return Err((
            "gamma-owner-recorded".to_owned(),
            format!("output {output_id:?} not marked owned after grant"),
        ));
    }
    Ok(())
}

fn verify_rejected(log: GammaEventLog) -> Result<(), (String, String)> {
    if !log.failed || log.gamma_size.is_some() {
        return Err((
            "gamma-contention-fails".to_owned(),
            format!("expected failed without gamma_size, got {log:?}"),
        ));
    }
    Ok(())
}

fn verify_invalid_gamma_error(probe: &GammaPeer) -> Result<(), (String, String)> {
    let Some(err) = probe.conn.protocol_error() else {
        return Err((
            "gamma-invalid-size-error".to_owned(),
            "mismatched LUT did not raise InvalidGamma".to_owned(),
        ));
    };
    if err.code != 1 {
        return Err((
            "gamma-invalid-size-code".to_owned(),
            format!("expected InvalidGamma (1), got {err:?}"),
        ));
    }
    Ok(())
}

fn verify_released(state: &mut KylverState, output_id: OutputId) -> Result<(), (String, String)> {
    if state.gamma_control.has_owner(output_id) {
        return Err((
            "gamma-destroy-releases".to_owned(),
            format!("destroy did not release ownership on {output_id:?}"),
        ));
    }
    let pending = state.gamma_control.take_pending_update_for(output_id);
    if pending != Some(PendingGammaUpdate::Reset) {
        return Err((
            "gamma-destroy-queues-reset".to_owned(),
            format!("expected PendingGammaUpdate::Reset, got {pending:?}"),
        ));
    }
    Ok(())
}

fn verify_hdr_revoked_gamma(
    state: &KylverState,
    output_id: OutputId,
) -> Result<(), (String, String)> {
    if state.gamma_control.has_owner(output_id) {
        return Err((
            "hdr-revokes-gamma-owner".to_owned(),
            format!("HDR did not revoke gamma owner on {output_id:?}"),
        ));
    }
    let flag_stuck = state
        .outputs
        .get(output_id)
        .is_some_and(|m| m.info.gamma_controlled);
    if flag_stuck {
        return Err((
            "hdr-clears-gamma-controlled".to_owned(),
            format!("gamma_controlled still true under HDR on {output_id:?}"),
        ));
    }
    Ok(())
}

struct ArbiterCtx {
    gamma_active: bool,
    hdr_active: bool,
    kelvin: u32,
    hw_ctm: bool,
}

fn verify_color_arbiter(state: &KylverState, output_id: OutputId) -> Result<(), (String, String)> {
    let gamma_active = state.gamma_control.has_active_lut(output_id);
    let hdr_active = state.gamma_control.is_output_hdr_active(output_id);
    let kelvin = state.night_light.effective_kelvin();
    let arbiter = ColorControlArbiter;
    for hw_ctm in [false, true] {
        let plan = arbiter.resolve_with_hdr(output_id, gamma_active, kelvin, hw_ctm, hdr_active);
        let ctx = ArbiterCtx {
            gamma_active,
            hdr_active,
            kelvin,
            hw_ctm,
        };
        check_plan_invariants(plan, &ctx)?;
    }
    Ok(())
}

fn check_plan_invariants(plan: OutputColorPlan, ctx: &ArbiterCtx) -> Result<(), (String, String)> {
    if ctx.hdr_active {
        return check_hdr_plan(plan);
    }
    if ctx.gamma_active {
        return check_gamma_plan(plan);
    }
    if ctx.kelvin < 6500 {
        return check_warm_plan(plan, ctx.kelvin, ctx.hw_ctm);
    }
    Ok(())
}

fn check_hdr_plan(plan: OutputColorPlan) -> Result<(), (String, String)> {
    if plan.gamma_lut != GammaLutPolicy::Identity || !plan.ctm_matrix.is_identity() {
        return Err((
            "arbiter-hdr-no-hw-lut-ctm".to_owned(),
            format!("HDR plan used HW LUT/CTM: {plan:?}"),
        ));
    }
    Ok(())
}

fn check_gamma_plan(plan: OutputColorPlan) -> Result<(), (String, String)> {
    let yielded = plan.gamma_lut == GammaLutPolicy::ClientLut
        && plan.ctm_matrix.is_identity()
        && plan.shader_ctm.is_none();
    if !yielded {
        return Err((
            "arbiter-gamma-yields-night-light".to_owned(),
            format!("gamma owner active but plan did not yield: {plan:?}"),
        ));
    }
    Ok(())
}

fn check_warm_plan(
    plan: OutputColorPlan,
    kelvin: u32,
    hw_ctm: bool,
) -> Result<(), (String, String)> {
    let uses_hw = !plan.ctm_matrix.is_identity() && plan.shader_ctm.is_none();
    let uses_shader = plan.shader_ctm.is_some() && plan.has_ctm_color_override;
    if hw_ctm && !uses_hw {
        return Err((
            "arbiter-warm-hw-ctm".to_owned(),
            format!("expected HW CTM for {kelvin}K, got {plan:?}"),
        ));
    }
    if !hw_ctm && !uses_shader {
        return Err((
            "arbiter-warm-shader-ctm".to_owned(),
            format!("expected shader CTM for {kelvin}K, got {plan:?}"),
        ));
    }
    Ok(())
}

fn valid_lut_bytes(size: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(size * 6);
    for _ch in 0..3 {
        for i in 0..size {
            let v = u16::try_from((i * 65535) / (size - 1).max(1)).unwrap_or(u16::MAX);
            out.extend_from_slice(&v.to_ne_bytes());
        }
    }
    out
}
