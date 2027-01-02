// SPDX-License-Identifier: MIT

mod choices;
mod external;
mod geometry;
mod popups;

use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_shell_core::{
    ActiveModalState, BarAnchorRegistry, BarEdge, CpuPanelRuntime, DisplayCutouts,
    LockStateMachine, LogicalRect, NotchSpec, PopupCoordinator, TooltipManager, TooltipRequest,
};

use rune::{Cx, El, FontSmoothing, col, text};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use kylver_tear_support::LocalBox;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ShellCoreAction {
    // Cutouts
    CutoutInsert {
        connector: String,
        height: f32,
        edge: u8,
        floor: Option<f32>,
    },
    CutoutQuery {
        connector: String,
        bar_edge: u8,
        bar_size: f32,
    },
    CutoutFromJson(String),
    // TooltipManager
    TooltipEnter {
        owner_id: String,
        text: String,
        is_panel: bool,
        edge: u8,
        mon_gid: Option<u32>,
    },
    TooltipHeartbeat(String),
    TooltipLeave(String),
    TooltipTick(u64),
    TooltipWatchdog {
        advance_ms: u64,
        hover_alive: bool,
    },
    TooltipSyncText {
        owner_id: String,
        new_text: String,
        is_panel: bool,
        mon_gid: Option<u32>,
    },
    TooltipDismiss {
        preserve_warm: bool,
    },
    // PopupCoordinator & BarAnchorRegistry
    RegisterBarTarget {
        owner_id: String,
        section: u8,
        order: usize,
        x: f32,
        has_panel: bool,
        mon_gid: Option<u32>,
    },
    ClearBarTargets(Option<u32>),
    RequestPopupCard {
        owner_id: String,
        section: u8,
        mon_gid: Option<u32>,
        toggle_if_same: bool,
    },
    RequestKeyboardPanel {
        owner_id: String,
        section: u8,
        mon_gid: Option<u32>,
        prime_ms: u64,
        toggle_if_same: bool,
    },
    AdvanceFocusPrime(u64),
    BackdropClick {
        x: f32,
        y: f32,
    },
    CyclePanel(bool),
    DismissPopout,
    DismissIfOwner(String),
    DismissForMonitor(u32),
    // SurfacePlacement & Geometry edge checks
    CheckPlacement {
        edge: u8,
        thickness: f32,
        fx: f32,
        fy: f32,
        floating: bool,
        mon_w: f32,
        mon_h: f32,
    },
    CheckTooltipRect {
        is_panel: bool,
        edge: u8,
        ax: f32,
        ay: f32,
        mon_w: f32,
        mon_h: f32,
    },
    // CpuPanelRuntime
    PanelSetViewport {
        w: f32,
        h: f32,
        scale: f32,
    },
    PanelStepFrame {
        dt: f64,
        ack_done: bool,
    },
    PanelForceResync,
    // Ephemeral Luau panel & content-id popout lifecycle
    RequestLuauPopout {
        owner_id: String,
        content_panel_id: Option<String>,
        section: u8,
        mon_gid: Option<u32>,
        toggle_if_same: bool,
    },
    ReplacePopoutWithReturn {
        owner_id: String,
        content_panel_id: Option<String>,
        section: u8,
        mon_gid: Option<u32>,
    },
    PopReturnPopout,
    DismissIfOwnerOrContent {
        ext_id: String,
        panel_id: Option<String>,
    },
    RefreshLuauPanel {
        output_gid: Option<u32>,
        output_name: String,
        mon_w: f32,
        mon_h: f32,
        scale: f32,
    },
    // ActiveModalState & XKB layout snapshots
    OpenModal {
        ext_id: String,
        target_window_id: Option<u64>,
        monitor: Option<String>,
    },
    CloseModalIfExt(String),
    ClearModal,
    CheckModalXkbLayout {
        active_short: String,
        active_index: u32,
        layouts: Vec<(u32, String)>,
    },
    // LockStateMachine out-of-order compositor & PAM events
    LockSetPam(bool),
    LockRequest,
    LockCompositorLocked,
    LockCompositorFinished,
    LockSurfaceCommitted(u32),
    LockOutputRemoved(u32),
    LockOutputFocused(u32),
    LockClearOutputs,
    LockTypeChar(char),
    LockBackspace,
    LockClear,
    LockSubmit,
    LockPamResult(u8),
    LockRuntimeError(String),
    LockWake,
}

fn edge_from_u8(v: u8) -> BarEdge {
    match v % 4 {
        0 => BarEdge::Top,
        1 => BarEdge::Bottom,
        2 => BarEdge::Left,
        _ => BarEdge::Right,
    }
}

fn bar_rect(x: f32) -> LogicalRect {
    LogicalRect {
        x,
        y: 0.0,
        width: 40.0,
        height: 30.0,
    }
}

fn dummy_panel_view(counter: &u32, _cx: &mut Cx<u32>) -> El {
    col()
        .w_full()
        .h_full()
        .child(text(format!("frame-{counter}")))
}

pub struct ShellCoreApp {
    pub cutouts: DisplayCutouts,
    pub tooltips: TooltipManager,
    pub popups: PopupCoordinator,
    pub anchors: BarAnchorRegistry,
    pub modals: ActiveModalState,
    pub lock: LockStateMachine,
    pub runtime: CpuPanelRuntime<u32>,
    pub now: Instant,
    pub last_frame_seq: u32,
    pub invariant_err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ShellCoreSnap {
    pub cutouts_len: usize,
    pub tooltip_visible: bool,
    pub active_popout: Option<String>,
    pub active_modal: Option<String>,
    pub lock_locked: bool,
    pub anchors_len: usize,
    pub frame_seq: u32,
}

pub struct ShellCoreHost;

fn valid_bar_size(size: f32) -> bool {
    size.is_finite() && size >= 0.0
}

impl ShellCoreApp {
    fn query_cutout(&mut self, connector: String, bar_edge: u8, bar_size: f32) {
        let edge = edge_from_u8(bar_edge);
        let eff = self.cutouts.effective_bar_size(&connector, edge, bar_size);
        let _ = self.cutouts.center_beside_right(&connector, edge, bar_size);
        if !valid_bar_size(eff) {
            let tag = if self.cutouts.get(&connector).is_none() && !valid_bar_size(bar_size) {
                "known:cutout-effective-bar-size-unsanitized-missing-connector"
            } else {
                "cutout-effective-size-nonneg"
            };
            self.invariant_err = Some((
                tag.to_owned(),
                format!(
                    "effective_bar_size({connector:?}, {edge:?}, {bar_size}) = {eff} (negative or non-finite)"
                ),
            ));
        }
        if valid_bar_size(bar_size) && eff < bar_size {
            self.invariant_err = Some((
                "cutout-effective-size-ge-base".to_owned(),
                format!("effective_bar_size={eff} < bar_size={bar_size}"),
            ));
        }
    }

    fn step_frame(&mut self, dt: f64, ack_done: bool) {
        let _ = self.runtime.update_state(|c, _| {
            *c = c.wrapping_add(1);
            true
        });
        match self.runtime.step_frame(dt, PanelGlassSpec::default()) {
            Ok(Some(meta)) => {
                if meta.frame_seq <= self.last_frame_seq {
                    self.invariant_err = Some((
                        "panel-frame-seq-monotonic".to_owned(),
                        format!(
                            "frame_seq {} did not advance past {}",
                            meta.frame_seq, self.last_frame_seq
                        ),
                    ));
                }
                self.last_frame_seq = meta.frame_seq;
                if ack_done {
                    self.runtime.on_frame_done(meta.slot_idx, meta.frame_seq);
                }
            }
            Ok(None) => {}
            Err(e) => {
                self.invariant_err = Some((
                    "panel-step-frame-ok".to_owned(),
                    format!("step_frame failed: {e}"),
                ));
            }
        }
    }

    fn check_invariants(&mut self) {
        // Cross-cutting invariants after every step:
        // 1. TooltipManager visibility agrees with visible_request() and active_rect().
        let vis = self.tooltips.is_visible();
        if vis != self.tooltips.visible_request().is_some() {
            self.invariant_err = Some((
                "tooltip-visible-request-agrees".to_owned(),
                format!("is_visible={vis} disagrees with visible_request()"),
            ));
        }
        if vis != self.tooltips.active_rect().is_some() {
            self.invariant_err = Some((
                "tooltip-visible-rect-agrees".to_owned(),
                format!("is_visible={vis} disagrees with active_rect()"),
            ));
        }

        // 2. PopupCoordinator single-active consistency.
        if self.popups.active().is_some() != self.popups.active_popout_owner().is_some()
            || self.popups.active().is_some() != self.popups.active_rect().is_some()
        {
            self.invariant_err = Some((
                "popup-active-consistency".to_owned(),
                "PopupCoordinator active/owner/rect out of sync".to_owned(),
            ));
        }

        // 3. CpuPanelRuntime always keeps FontSmoothing::Off.
        if self.runtime.font_smoothing() != FontSmoothing::Off {
            self.invariant_err = Some((
                "panel-font-smoothing-off".to_owned(),
                "CpuPanelRuntime lost FontSmoothing::Off".to_owned(),
            ));
        }

        if self.invariant_err.is_none() {
            self.check_external_invariants();
        }
    }

    fn apply(&mut self, action: ShellCoreAction) {
        use ShellCoreAction::*;
        match action {
            CutoutInsert {
                connector,
                height,
                edge,
                floor,
            } => self.cutouts.insert(NotchSpec {
                connector,
                height,
                width: 180.0,
                edge: edge_from_u8(edge),
                notch_floor: floor,
            }),
            CutoutQuery {
                connector,
                bar_edge,
                bar_size,
            } => self.query_cutout(connector, bar_edge, bar_size),
            CutoutFromJson(raw) => {
                if let Ok(parsed) = DisplayCutouts::from_json(&raw) {
                    self.cutouts = parsed;
                }
            }
            TooltipEnter { .. }
            | TooltipHeartbeat(_)
            | TooltipLeave(_)
            | TooltipTick(_)
            | TooltipWatchdog { .. }
            | TooltipSyncText { .. }
            | TooltipDismiss { .. } => self.apply_tooltip(action),
            RegisterBarTarget { .. }
            | ClearBarTargets(_)
            | RequestPopupCard { .. }
            | RequestKeyboardPanel { .. }
            | AdvanceFocusPrime(_)
            | BackdropClick { .. }
            | CyclePanel(_)
            | DismissPopout
            | DismissIfOwner(_)
            | DismissForMonitor(_) => self.apply_popup(action),
            CheckPlacement { .. } | CheckTooltipRect { .. } => self.check_geometry(action),
            PanelSetViewport { w, h, scale } => self.runtime.set_viewport((w, h), scale),
            PanelStepFrame { dt, ack_done } => self.step_frame(dt, ack_done),
            PanelForceResync => {
                self.runtime.force_full_atlas_resync();
                let _ = self.runtime.take_ring_reattach();
            }
            other => self.apply_external(other),
        }
    }

    fn apply_tooltip(&mut self, action: ShellCoreAction) {
        use ShellCoreAction::*;
        match action {
            TooltipEnter {
                owner_id,
                text,
                is_panel,
                edge,
                mon_gid,
            } => {
                let req = TooltipRequest {
                    owner_id,
                    text,
                    anchor_rect: bar_rect(100.0),
                    bar_edge: edge_from_u8(edge),
                    is_panel,
                    monitor_size: (1920.0, 1080.0),
                    monitor_global_id: mon_gid,
                };
                let _ = self.tooltips.hover_enter(req, self.now);
            }
            TooltipHeartbeat(owner) => {
                self.tooltips.hover_heartbeat(&owner, self.now);
            }
            TooltipLeave(owner) => {
                let _ = self.tooltips.hover_leave(&owner, self.now);
            }
            TooltipTick(ms) => {
                self.now += Duration::from_millis(ms);
                let _ = self.tooltips.tick(self.now);
            }
            TooltipWatchdog {
                advance_ms,
                hover_alive,
            } => {
                self.now += Duration::from_millis(advance_ms);
                let _ = self.tooltips.watchdog_tick(self.now, hover_alive);
            }
            TooltipSyncText {
                owner_id,
                new_text,
                is_panel,
                mon_gid,
            } => {
                let _ = self.tooltips.sync_owner_texts_for_surface(
                    mon_gid,
                    is_panel,
                    &[(owner_id, new_text)],
                    self.now,
                );
            }
            TooltipDismiss { preserve_warm } => {
                let _ = self.tooltips.dismiss(self.now, preserve_warm);
            }
            _ => unreachable!("expected tooltip action"),
        }
    }
}

impl Host for ShellCoreHost {
    type App = LocalBox<ShellCoreApp>;
    type Action = ShellCoreAction;
    type Reply = ();
    type Snap = ShellCoreSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<LocalBox<ShellCoreApp>, Failure> {
        LocalBox::new(|| {
            let runtime =
                CpuPanelRuntime::new("tear-panel", 0_u32, dummy_panel_view, (320.0, 200.0), 1.0)
                    .map_err(|e| Failure::assert("cpu-panel-runtime-init", format!("{e}")))?;
            Ok(ShellCoreApp {
                cutouts: DisplayCutouts::empty(),
                tooltips: TooltipManager::new(),
                popups: PopupCoordinator::new(),
                anchors: BarAnchorRegistry::new(),
                modals: ActiveModalState::new(),
                lock: LockStateMachine::new(true),
                runtime,
                now: Instant::now(),
                last_frame_seq: 0,
                invariant_err: None,
            })
        })
    }

    fn act(
        &self,
        app: &mut LocalBox<ShellCoreApp>,
        action: ShellCoreAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.exec(move |app| {
            app.invariant_err = None;

            app.apply(action);
            app.check_invariants();
        });
        Ok(())
    }

    fn observe(&self, app: &LocalBox<ShellCoreApp>, _ctx: &HostCtx) -> Option<ShellCoreSnap> {
        app.exec(|app| {
            Some(ShellCoreSnap {
                cutouts_len: app.cutouts.len(),
                tooltip_visible: app.tooltips.is_visible(),
                active_popout: app.popups.active_popout_owner().map(str::to_owned),
                active_modal: app.modals.get().map(|m| m.ext_id),
                lock_locked: app.lock.is_locked(),
                anchors_len: app.anchors.len(),
                frame_seq: app.runtime.frame_seq(),
            })
        })
    }
}

pub struct ShellCoreTest;

impl Test for ShellCoreTest {
    type State = ();
    type Action = ShellCoreAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "shell-core".to_owned(),
            description: Some(
                "DisplayCutouts, TooltipManager, PopupCoordinator, BarAnchorRegistry, SurfacePlacement, and CpuPanelRuntime"
                    .to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["core".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("core", ShellCoreHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<ShellCoreAction>> {
        let mut choices = Vec::new();
        choices.extend(choices::cutouts());
        choices.extend(choices::tooltips());
        choices.extend(choices::popups());
        choices.extend(choices::geometry());
        choices.extend(choices::panel());
        choices.extend(choices::luau_popouts());
        choices.extend(choices::modals());
        choices.extend(choices::session_lock());
        choices
    }

    fn act(&self, w: &mut World<'_, ()>, action: ShellCoreAction) -> Result<(), Failure> {
        w.send("core", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let err = w
            .app::<LocalBox<ShellCoreApp>>("core")
            .exec(|app| app.invariant_err.clone());
        if let Some((name, msg)) = err {
            let name = name.strip_prefix("known:").unwrap_or(&name).to_owned();
            return Err(Failure::assert(name, msg));
        }
        Ok(())
    }
}
