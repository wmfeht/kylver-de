// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use kylver_core::OutputId;
use kylver_protocol::ipc::OutputSummary;
use serde::{Deserialize, Serialize};
use wayland_client::{
    Connection, EventQueue, Proxy, QueueHandle, WEnum,
    backend::ObjectId,
    delegate_dispatch, delegate_noop,
    protocol::{
        wl_output::Transform as WlTransform,
        wl_registry::{self, WlRegistry},
    },
};
use wayland_protocols_wlr::output_management::v1::client::{
    zwlr_output_configuration_head_v1::ZwlrOutputConfigurationHeadV1,
    zwlr_output_configuration_v1::{self, ZwlrOutputConfigurationV1},
    zwlr_output_head_v1::{self, AdaptiveSyncState, ZwlrOutputHeadV1},
    zwlr_output_manager_v1::{self, ZwlrOutputManagerV1},
    zwlr_output_mode_v1::{self, ZwlrOutputModeV1},
};

use super::wire::{HandleEvent, TestDispatch, WireServer, dp2_hotplug_summary};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WlrConfigScenario {
    ApplyTransformsAndScale,
    TestValidNoMutate,
    StaleSerialCancel { apply: bool },
    DisableSecondary,
    DisableAllHeads,
    ReenableAllHeads,
    EnableAdaptiveSyncVrrCapable,
    EnableAdaptiveSyncUnsupported,
    CustomModeValid,
    DestroyWithoutCommit,
}

#[derive(Clone, Debug, Default)]
struct ModeRecord {
    proxy: Option<ZwlrOutputModeV1>,
    width: i32,
    height: i32,
    refresh: i32,
}

#[derive(Clone, Debug, Default)]
struct HeadRecord {
    proxy: Option<ZwlrOutputHeadV1>,
    name: String,
    enabled: bool,
    position: (i32, i32),
    transform: i32,
    scale: f64,
    finished: bool,
    mode_ids: Vec<ObjectId>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ConfigOutcome {
    succeeded: bool,
    failed: bool,
    cancelled: bool,
}

impl ConfigOutcome {
    fn total_events(self) -> usize {
        usize::from(self.succeeded) + usize::from(self.failed) + usize::from(self.cancelled)
    }

    fn is_only_cancelled(self) -> bool {
        self.cancelled && !self.succeeded && !self.failed
    }
}

#[derive(Default)]
struct WlrClientData {
    manager: Option<ZwlrOutputManagerV1>,
    heads: HashMap<ObjectId, HeadRecord>,
    modes: HashMap<ObjectId, ModeRecord>,
    done_serials: Vec<u32>,
    outcomes: Vec<ConfigOutcome>,
}

delegate_dispatch!(WlrClientData: [WlRegistry: ()] => TestDispatch);
delegate_dispatch!(WlrClientData: [ZwlrOutputModeV1: ()] => TestDispatch);
delegate_dispatch!(WlrClientData: [ZwlrOutputConfigurationV1: usize] => TestDispatch);
delegate_noop!(WlrClientData: ignore ZwlrOutputConfigurationHeadV1);

impl HandleEvent<WlRegistry> for WlrClientData {
    fn handle(
        &mut self,
        ev: wl_registry::Event,
        (): &(),
        (reg, qh): (&WlRegistry, &QueueHandle<Self>),
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
            && interface == "zwlr_output_manager_v1"
        {
            self.manager = Some(reg.bind(name, version.min(4), qh, ()));
        }
    }
}

macro_rules! impl_wlr_child_dispatch {
    ($iface:ty, $handler:ident, [$($opcode:path => ($child:ty, ())),* $(,)?]) => {
        impl wayland_client::Dispatch<$iface, ()> for WlrClientData {
            fn event(
                state: &mut Self,
                proxy: &$iface,
                ev: <$iface as wayland_client::Proxy>::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                state.$handler(proxy, ev);
            }

            wayland_client::event_created_child!(
                WlrClientData,
                $iface,
                [$($opcode => ($child, ())),*]
            );
        }
    };
}

impl_wlr_child_dispatch!(
    ZwlrOutputManagerV1,
    handle_manager,
    [zwlr_output_manager_v1::EVT_HEAD_OPCODE => (ZwlrOutputHeadV1, ())]
);

impl WlrClientData {
    fn handle_manager(&mut self, _: &ZwlrOutputManagerV1, ev: zwlr_output_manager_v1::Event) {
        match ev {
            zwlr_output_manager_v1::Event::Head { head } => {
                let id = head.id();
                self.heads.insert(
                    id,
                    HeadRecord {
                        proxy: Some(head),
                        ..HeadRecord::default()
                    },
                );
            }
            zwlr_output_manager_v1::Event::Done { serial } => self.done_serials.push(serial),
            _ => {}
        }
    }

    fn handle_head(&mut self, head: &ZwlrOutputHeadV1, ev: zwlr_output_head_v1::Event) {
        let rec = self.heads.entry(head.id()).or_default();
        match ev {
            zwlr_output_head_v1::Event::Name { name } => rec.name = name,
            zwlr_output_head_v1::Event::Mode { mode } => {
                let mid = mode.id();
                rec.mode_ids.push(mid.clone());
                self.modes.insert(
                    mid,
                    ModeRecord {
                        proxy: Some(mode),
                        ..ModeRecord::default()
                    },
                );
            }
            zwlr_output_head_v1::Event::Enabled { enabled } => rec.enabled = enabled != 0,
            zwlr_output_head_v1::Event::Position { x, y } => rec.position = (x, y),
            zwlr_output_head_v1::Event::Transform {
                transform: WEnum::Value(t),
            } => {
                rec.transform = t as i32;
            }
            zwlr_output_head_v1::Event::Scale { scale } => rec.scale = scale,
            zwlr_output_head_v1::Event::Finished => rec.finished = true,
            _ => {}
        }
    }
}

impl_wlr_child_dispatch!(
    ZwlrOutputHeadV1,
    handle_head,
    [zwlr_output_head_v1::EVT_MODE_OPCODE => (ZwlrOutputModeV1, ())]
);

impl HandleEvent<ZwlrOutputModeV1> for WlrClientData {
    fn handle(
        &mut self,
        ev: zwlr_output_mode_v1::Event,
        (): &(),
        (mode, _): (&ZwlrOutputModeV1, &QueueHandle<Self>),
    ) {
        let rec = self.modes.entry(mode.id()).or_default();
        match ev {
            zwlr_output_mode_v1::Event::Size { width, height } => {
                rec.width = width;
                rec.height = height;
            }
            zwlr_output_mode_v1::Event::Refresh { refresh } => rec.refresh = refresh,
            _ => {}
        }
    }
}

impl HandleEvent<ZwlrOutputConfigurationV1, usize> for WlrClientData {
    fn handle(
        &mut self,
        ev: zwlr_output_configuration_v1::Event,
        &slot: &usize,
        _: (&ZwlrOutputConfigurationV1, &QueueHandle<Self>),
    ) {
        let Some(out) = self.outcomes.get_mut(slot) else {
            return;
        };
        match ev {
            zwlr_output_configuration_v1::Event::Succeeded => out.succeeded = true,
            zwlr_output_configuration_v1::Event::Failed => out.failed = true,
            zwlr_output_configuration_v1::Event::Cancelled => out.cancelled = true,
            _ => {}
        }
    }
}

struct LiveHead {
    name: String,
    proxy: ZwlrOutputHeadV1,
    modes: Vec<ZwlrOutputModeV1>,
}

struct TxSnapshot<'a> {
    scenario: WlrConfigScenario,
    outcome: ConfigOutcome,
    serial_before: u32,
    snap_before: &'a [OutputSummary],
}

pub(super) struct OutputMgmtHarness {
    conn: Connection,
    queue: EventQueue<WlrClientData>,
    data: WlrClientData,
    toggle_phase: u32,
    hotplugged_dp2: Option<OutputId>,
}

impl OutputMgmtHarness {
    pub(super) fn connect(srv: &mut WireServer<'_>) -> Result<Self, String> {
        let conn = srv.connect_client()?;
        let mut queue = conn.new_event_queue::<WlrClientData>();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut data = WlrClientData::default();
        srv.pump(&conn, &mut queue, &mut data);
        if data.manager.is_none() || data.done_serials.is_empty() {
            return Err("zwlr_output_manager_v1 missing or no initial done(serial)".to_owned());
        }
        Ok(Self {
            conn,
            queue,
            data,
            toggle_phase: 0,
            hotplugged_dp2: None,
        })
    }

    pub(super) fn pump(&mut self, srv: &mut WireServer<'_>) {
        srv.pump(&self.conn, &mut self.queue, &mut self.data);
    }

    pub(super) fn last_serial(&self) -> u32 {
        self.data.done_serials.last().copied().unwrap_or(0)
    }

    pub(super) fn live_head_count(&self) -> usize {
        self.data.heads.values().filter(|h| !h.finished).count()
    }

    pub(super) fn run_scenario(
        &mut self,
        srv: &mut WireServer<'_>,
        scenario: WlrConfigScenario,
    ) -> Result<(), (String, String)> {
        self.pump(srv);
        self.check_protocol_ok()?;
        match scenario {
            WlrConfigScenario::DestroyWithoutCommit => self.destroy_without_commit(srv),
            WlrConfigScenario::StaleSerialCancel { apply } => self.stale_serial_tx(srv, apply),
            _ => self.live_transaction(srv, scenario),
        }
    }

    pub(super) fn toggle_hotplug_dp2(
        &mut self,
        srv: &mut WireServer<'_>,
    ) -> Result<(), (String, String)> {
        self.pump(srv);
        let serial_before = self.last_serial();
        if let Some(dp2_id) = self.hotplugged_dp2.take() {
            let _ = srv.state.remove_output(dp2_id);
        } else {
            self.hotplugged_dp2 = Some(srv.state.add_output(dp2_hotplug_summary()));
        }
        self.pump(srv);
        if self.last_serial() == serial_before {
            return Err((
                "wlr-hotplug-bumps-serial".to_owned(),
                format!("hotplug kept serial at {serial_before}"),
            ));
        }
        let has_dp2 = self.has_live_head("DP-2");
        if self.hotplugged_dp2.is_some() != has_dp2 {
            return Err((
                "wlr-hotplug-head-sync".to_owned(),
                format!(
                    "hotplugged={:?} but live_dp2={has_dp2}",
                    self.hotplugged_dp2
                ),
            ));
        }
        Ok(())
    }

    fn has_live_head(&self, name: &str) -> bool {
        self.data
            .heads
            .values()
            .any(|h| !h.finished && h.name == name)
    }

    fn live_heads(&self) -> Vec<LiveHead> {
        let mut heads: Vec<_> = self
            .data
            .heads
            .values()
            .filter(|h| !h.finished)
            .filter_map(|h| {
                let proxy = h.proxy.clone()?;
                let modes = h
                    .mode_ids
                    .iter()
                    .filter_map(|id| self.data.modes.get(id).and_then(|m| m.proxy.clone()))
                    .collect();
                Some(LiveHead {
                    name: h.name.clone(),
                    proxy,
                    modes,
                })
            })
            .collect();
        heads.sort_by(|a, b| a.name.cmp(&b.name));
        heads
    }

    fn check_protocol_ok(&self) -> Result<(), (String, String)> {
        if let Some(err) = self.conn.protocol_error() {
            return Err(("wlr-protocol-error".to_owned(), format!("{err:?}")));
        }
        Ok(())
    }

    fn destroy_without_commit(&mut self, srv: &mut WireServer<'_>) -> Result<(), (String, String)> {
        let before = srv.state.output_management.active_config_count();
        let serial = self.last_serial();
        let mgr = self.data.manager.clone().expect("manager");
        let slot = self.alloc_outcome_slot();
        let cfg = mgr.create_configuration(serial, &self.queue.handle(), slot);
        cfg.destroy();
        self.pump(srv);
        let after = srv.state.output_management.active_config_count();
        if after != before {
            return Err((
                "wlr-destroy-cleans-config".to_owned(),
                format!("active_config_count {before} -> {after}"),
            ));
        }
        if self.data.outcomes[slot].total_events() != 0 {
            return Err((
                "wlr-destroy-no-events".to_owned(),
                format!("destroyed config emitted {:?}", self.data.outcomes[slot]),
            ));
        }
        Ok(())
    }

    fn stale_serial_tx(
        &mut self,
        srv: &mut WireServer<'_>,
        apply: bool,
    ) -> Result<(), (String, String)> {
        let live_serial = self.last_serial();
        let stale_serial = live_serial.wrapping_add(1337);
        let snap_before = srv.state.compositor_snapshot().outputs;
        let slot = self.submit_config(stale_serial, apply, |cfg, qh, heads| {
            for h in heads {
                let _ = cfg.enable_head(&h.proxy, qh, ());
            }
        });
        self.pump(srv);
        let out = self.data.outcomes[slot];
        if !out.is_only_cancelled() {
            return Err((
                "wlr-stale-serial-cancels".to_owned(),
                format!("stale serial {stale_serial} yielded {out:?}"),
            ));
        }
        if srv.state.compositor_snapshot().outputs != snap_before {
            return Err((
                "wlr-stale-serial-no-mutation".to_owned(),
                "stale serial mutated outputs".to_owned(),
            ));
        }
        Ok(())
    }

    fn live_transaction(
        &mut self,
        srv: &mut WireServer<'_>,
        scenario: WlrConfigScenario,
    ) -> Result<(), (String, String)> {
        let serial_before = self.last_serial();
        let snap_before = srv.state.compositor_snapshot().outputs;
        let apply = !matches!(scenario, WlrConfigScenario::TestValidNoMutate);
        self.toggle_phase = self.toggle_phase.wrapping_add(1);
        let phase = self.toggle_phase;

        let slot = self.submit_config(serial_before, apply, |cfg, qh, heads| {
            configure_heads(cfg, qh, heads, (scenario, phase));
        });
        self.pump(srv);
        self.check_protocol_ok()?;

        let outcome = self.data.outcomes[slot];
        if outcome.total_events() != 1 {
            return Err((
                "wlr-exactly-one-outcome".to_owned(),
                format!("scenario {scenario:?} emitted {outcome:?}"),
            ));
        }
        let tx = TxSnapshot {
            scenario,
            outcome,
            serial_before,
            snap_before: &snap_before,
        };
        self.verify_live_outcome(srv, &tx)
    }

    fn verify_live_outcome(
        &self,
        srv: &WireServer<'_>,
        tx: &TxSnapshot<'_>,
    ) -> Result<(), (String, String)> {
        let snap_after = srv.state.compositor_snapshot().outputs;
        match tx.scenario {
            WlrConfigScenario::TestValidNoMutate => self.check_test_outcome(tx, &snap_after),
            WlrConfigScenario::EnableAdaptiveSyncUnsupported => {
                check_failed_outcome(tx.outcome, tx.snap_before, &snap_after)
            }
            _ => self.check_apply_outcome(tx, &snap_after),
        }
    }

    fn check_test_outcome(
        &self,
        tx: &TxSnapshot<'_>,
        snap_after: &[OutputSummary],
    ) -> Result<(), (String, String)> {
        if !tx.outcome.succeeded {
            return Err((
                "wlr-test-succeeds".to_owned(),
                format!("got {:?}", tx.outcome),
            ));
        }
        if snap_after != tx.snap_before || self.last_serial() != tx.serial_before {
            return Err((
                "wlr-test-no-side-effect".to_owned(),
                "test mutated outputs or bumped serial".to_owned(),
            ));
        }
        Ok(())
    }

    fn check_apply_outcome(
        &self,
        tx: &TxSnapshot<'_>,
        snap_after: &[OutputSummary],
    ) -> Result<(), (String, String)> {
        if !tx.outcome.succeeded {
            return Err((
                "wlr-valid-apply-succeeds".to_owned(),
                format!("scenario {:?} failed: {:?}", tx.scenario, tx.outcome),
            ));
        }
        if head_fields_changed(tx.snap_before, snap_after) && self.last_serial() == tx.serial_before
        {
            return Err((
                "wlr-apply-bumps-serial".to_owned(),
                format!(
                    "scenario {:?} mutated heads without bumping serial",
                    tx.scenario
                ),
            ));
        }
        Ok(())
    }

    fn alloc_outcome_slot(&mut self) -> usize {
        let slot = self.data.outcomes.len();
        self.data.outcomes.push(ConfigOutcome::default());
        slot
    }

    fn submit_config(
        &mut self,
        serial: u32,
        apply: bool,
        build: impl FnOnce(&ZwlrOutputConfigurationV1, &QueueHandle<WlrClientData>, &[LiveHead]),
    ) -> usize {
        let mgr = self.data.manager.clone().expect("manager");
        let heads = self.live_heads();
        let slot = self.alloc_outcome_slot();
        let qh = self.queue.handle();
        let cfg = mgr.create_configuration(serial, &qh, slot);
        build(&cfg, &qh, &heads);
        if apply {
            cfg.apply();
        } else {
            cfg.test();
        }
        slot
    }
}

fn check_failed_outcome(
    outcome: ConfigOutcome,
    before: &[OutputSummary],
    after: &[OutputSummary],
) -> Result<(), (String, String)> {
    if !outcome.failed {
        return Err((
            "wlr-unsupported-vrr-fails".to_owned(),
            format!("enabling adaptive_sync on HDMI-A-1 yielded {outcome:?}"),
        ));
    }
    if after != before {
        return Err((
            "wlr-failed-no-mutation".to_owned(),
            "failed transaction mutated outputs".to_owned(),
        ));
    }
    Ok(())
}

fn head_key(o: &OutputSummary) -> (&str, u32, u32, u32, u32, u8, i32, i32, bool) {
    (
        o.name.as_str(),
        o.width,
        o.height,
        o.refresh_mhz,
        o.scale_120,
        o.transform,
        o.x,
        o.y,
        o.enabled,
    )
}

fn head_fields_changed(before: &[OutputSummary], after: &[OutputSummary]) -> bool {
    before.len() != after.len()
        || before
            .iter()
            .zip(after.iter())
            .any(|(a, b)| head_key(a) != head_key(b) || a.vrr != b.vrr)
}

fn configure_heads(
    cfg: &ZwlrOutputConfigurationV1,
    qh: &QueueHandle<WlrClientData>,
    heads: &[LiveHead],
    plan: (WlrConfigScenario, u32),
) {
    let (scenario, phase) = plan;
    for head in heads {
        let should_disable = matches!(scenario, WlrConfigScenario::DisableAllHeads)
            || (matches!(scenario, WlrConfigScenario::DisableSecondary) && head.name != "DP-1");
        if should_disable {
            cfg.disable_head(&head.proxy);
        } else {
            let ch = cfg.enable_head(&head.proxy, qh, ());
            apply_head_edits(&ch, head, (scenario, phase));
        }
    }
}

fn apply_head_edits(
    ch: &ZwlrOutputConfigurationHeadV1,
    head: &LiveHead,
    plan: (WlrConfigScenario, u32),
) {
    let (scenario, phase) = plan;
    match scenario {
        WlrConfigScenario::ApplyTransformsAndScale | WlrConfigScenario::TestValidNoMutate => {
            apply_transform_or_mode(ch, head, phase);
        }
        WlrConfigScenario::EnableAdaptiveSyncVrrCapable if head.name == "DP-1" => {
            let sync = if phase.is_multiple_of(2) {
                AdaptiveSyncState::Enabled
            } else {
                AdaptiveSyncState::Disabled
            };
            ch.set_adaptive_sync(sync);
        }
        WlrConfigScenario::EnableAdaptiveSyncUnsupported if head.name == "HDMI-A-1" => {
            ch.set_adaptive_sync(AdaptiveSyncState::Enabled);
        }
        WlrConfigScenario::CustomModeValid if head.name == "DP-1" => {
            ch.set_custom_mode(1920, 1080, 120_000);
        }
        WlrConfigScenario::ReenableAllHeads => {
            ch.set_scale(1.0);
            ch.set_transform(WlTransform::Normal);
        }
        _ => {}
    }
}

fn apply_transform_or_mode(ch: &ZwlrOutputConfigurationHeadV1, head: &LiveHead, phase: u32) {
    if head.name == "HDMI-A-1" {
        let transform = if phase.is_multiple_of(2) {
            WlTransform::_90
        } else {
            WlTransform::Normal
        };
        let scale = if phase.is_multiple_of(2) { 1.5 } else { 1.25 };
        ch.set_transform(transform);
        ch.set_scale(scale);
        ch.set_position(2560, i32::try_from((phase % 4) * 40).unwrap_or(0));
        return;
    }
    if let Some(mode) = head.modes.get(usize::try_from(phase % 2).unwrap_or(0)) {
        ch.set_mode(mode);
    }
}
