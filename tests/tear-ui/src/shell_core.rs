use std::time::{Duration, Instant};

use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_shell_core::{
    BackdropClickOutcome, BarAnchorRegistry, BarEdge, BarHitTarget, BarSection, BarWidgetAnchor,
    CpuPanelRuntime, DisplayCutouts, FOCUS_PRIME_DURATION, KeyboardMode, KeyboardPanelSpec,
    LogicalRect, NotchSpec, OutputInfo, PopoutKind, PopoutTransition, PopupCardSpec,
    PopupCoordinator, SurfacePlacement, TOOLTIP_INITIAL_DELAY, TOOLTIP_OFFSET_PX,
    TOOLTIP_WATCHDOG_INTERVAL, TooltipManager, TooltipRequest, bar_surface_origin_with_bleed,
    compute_panel_tooltip_rect, compute_popup_rect, compute_tooltip_rect,
};
use rune::{Cx, El, FontSmoothing, col, text};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

use crate::local_box::LocalBox;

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
}

fn edge_from_u8(v: u8) -> BarEdge {
    match v % 4 {
        0 => BarEdge::Top,
        1 => BarEdge::Bottom,
        2 => BarEdge::Left,
        _ => BarEdge::Right,
    }
}

fn section_from_u8(v: u8) -> BarSection {
    match v % 5 {
        0 => BarSection::Left,
        1 => BarSection::CenterBegin,
        2 => BarSection::Center,
        3 => BarSection::CenterEnd,
        _ => BarSection::Right,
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
    pub anchors_len: usize,
    pub frame_seq: u32,
}

pub struct ShellCoreHost;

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

        match action {
            ShellCoreAction::CutoutInsert {
                connector,
                height,
                edge,
                floor,
            } => {
                app.cutouts.insert(NotchSpec {
                    connector,
                    height,
                    width: 180.0,
                    edge: edge_from_u8(edge),
                    notch_floor: floor,
                });
            }
            ShellCoreAction::CutoutQuery {
                connector,
                bar_edge,
                bar_size,
            } => {
                let edge = edge_from_u8(bar_edge);
                let eff = app.cutouts.effective_bar_size(&connector, edge, bar_size);
                let _ = app.cutouts.center_beside_right(&connector, edge, bar_size);
                if !eff.is_finite() || eff < 0.0 {
                    let tag = if app.cutouts.get(&connector).is_none()
                        && (!bar_size.is_finite() || bar_size < 0.0)
                    {
                        "known:cutout-effective-bar-size-unsanitized-missing-connector"
                    } else {
                        "cutout-effective-size-nonneg"
                    };
                    app.invariant_err = Some((
                        tag.to_owned(),
                        format!(
                            "effective_bar_size({connector:?}, {edge:?}, {bar_size}) = {eff} (negative or non-finite)"
                        ),
                    ));
                }
                if bar_size.is_finite() && bar_size >= 0.0 && eff < bar_size {
                    app.invariant_err = Some((
                        "cutout-effective-size-ge-base".to_owned(),
                        format!("effective_bar_size={eff} < bar_size={bar_size}"),
                    ));
                }
            }
            ShellCoreAction::CutoutFromJson(raw) => {
                if let Ok(parsed) = DisplayCutouts::from_json(&raw) {
                    app.cutouts = parsed;
                }
            }
            ShellCoreAction::TooltipEnter {
                owner_id,
                text,
                is_panel,
                edge,
                mon_gid,
            } => {
                let req = TooltipRequest {
                    owner_id,
                    text,
                    anchor_rect: LogicalRect {
                        x: 100.0,
                        y: 0.0,
                        width: 40.0,
                        height: 30.0,
                    },
                    bar_edge: edge_from_u8(edge),
                    is_panel,
                    monitor_size: (1920.0, 1080.0),
                    monitor_global_id: mon_gid,
                };
                let _ = app.tooltips.hover_enter(req, app.now);
            }
            ShellCoreAction::TooltipHeartbeat(owner) => {
                app.tooltips.hover_heartbeat(&owner, app.now);
            }
            ShellCoreAction::TooltipLeave(owner) => {
                let _ = app.tooltips.hover_leave(&owner, app.now);
            }
            ShellCoreAction::TooltipTick(ms) => {
                app.now += Duration::from_millis(ms);
                let _ = app.tooltips.tick(app.now);
            }
            ShellCoreAction::TooltipWatchdog {
                advance_ms,
                hover_alive,
            } => {
                app.now += Duration::from_millis(advance_ms);
                let _ = app.tooltips.watchdog_tick(app.now, hover_alive);
            }
            ShellCoreAction::TooltipSyncText {
                owner_id,
                new_text,
                is_panel,
                mon_gid,
            } => {
                let _ = app.tooltips.sync_owner_texts_for_surface(
                    mon_gid,
                    is_panel,
                    &[(owner_id, new_text)],
                    app.now,
                );
            }
            ShellCoreAction::TooltipDismiss { preserve_warm } => {
                let _ = app.tooltips.dismiss(app.now, preserve_warm);
            }
            ShellCoreAction::RegisterBarTarget {
                owner_id,
                section,
                order,
                x,
                has_panel,
                mon_gid,
            } => {
                let rect = LogicalRect {
                    x,
                    y: 0.0,
                    width: 40.0,
                    height: 30.0,
                };
                app.popups.register_bar_target(BarHitTarget {
                    owner_id: owner_id.clone(),
                    section: section_from_u8(section),
                    order,
                    rect,
                    monitor_global_id: mon_gid,
                    has_panel,
                });
                app.anchors.record(BarWidgetAnchor {
                    owner_id,
                    monitor_name: mon_gid.map_or_else(|| "primary".to_owned(), |g| format!("DP-{g}")),
                    monitor_global_id: mon_gid,
                    section: section_from_u8(section),
                    order,
                    rect,
                    has_panel,
                });
            }
            ShellCoreAction::ClearBarTargets(mon_gid) => {
                app.popups.clear_bar_targets_for_monitor(mon_gid);
                if let Some(g) = mon_gid {
                    app.anchors.clear_monitor_global_id(g);
                }
            }
            ShellCoreAction::RequestPopupCard {
                owner_id,
                section,
                mon_gid,
                toggle_if_same,
            } => {
                let prev_owner = app.popups.active_popout_owner().map(str::to_owned);
                let spec = PopupCardSpec {
                    panel_id: format!("popup:{owner_id}"),
                    owner_id: owner_id.clone(),
                    section: section_from_u8(section),
                    anchor_rect: LogicalRect {
                        x: 500.0,
                        y: 0.0,
                        width: 40.0,
                        height: 30.0,
                    },
                    size: (300.0, 240.0),
                    max_height: None,
                    bar_edge: BarEdge::Top,
                    bar_thickness: 30.0,
                    gaps_out: 8.0,
                    monitor_size: (1920.0, 1080.0),
                    monitor_global_id: mon_gid,
                    outside_click_dismiss: true,
                };
                let tr = app
                    .popups
                    .request_popout(PopoutKind::Card(spec), toggle_if_same, app.now);
                if toggle_if_same && prev_owner.as_deref() == Some(owner_id.as_str()) {
                    if !matches!(tr, PopoutTransition::ToggledOff { .. })
                        || app.popups.active().is_some()
                    {
                        app.invariant_err = Some((
                            "popup-toggle-off".to_owned(),
                            format!("expected ToggledOff for {owner_id}, got {tr:?}"),
                        ));
                    }
                }
            }
            ShellCoreAction::RequestKeyboardPanel {
                owner_id,
                section,
                mon_gid,
                prime_ms,
                toggle_if_same,
            } => {
                let spec = KeyboardPanelSpec {
                    panel_id: format!("panel:{owner_id}"),
                    owner_id,
                    section: section_from_u8(section),
                    anchor_rect: LogicalRect {
                        x: 1600.0,
                        y: 0.0,
                        width: 40.0,
                        height: 30.0,
                    },
                    card_size: (320.0, 360.0),
                    bar_edge: BarEdge::Top,
                    bar_thickness: 30.0,
                    gaps_out: 8.0,
                    monitor_size: (1920.0, 1080.0),
                    monitor_global_id: mon_gid,
                    focus_prime_duration: Duration::from_millis(prime_ms),
                };
                let _ = app.popups.request_popout(
                    PopoutKind::KeyboardPanel(spec),
                    toggle_if_same,
                    app.now,
                );
            }
            ShellCoreAction::AdvanceFocusPrime(ms) => {
                app.now += Duration::from_millis(ms);
                let before_mode = app.popups.active().map(|a| a.active_keyboard_mode());
                let transitioned = app.popups.advance_focus_prime(app.now);
                let after_mode = app.popups.active().map(|a| a.active_keyboard_mode());
                if transitioned && after_mode != Some(KeyboardMode::OnDemand) {
                    app.invariant_err = Some((
                        "focus-prime-transitions-ondemand".to_owned(),
                        format!("advance_focus_prime returned true but mode is {after_mode:?}"),
                    ));
                }
                if before_mode == Some(KeyboardMode::OnDemand)
                    && after_mode == Some(KeyboardMode::Exclusive)
                {
                    app.invariant_err = Some((
                        "focus-prime-no-revert".to_owned(),
                        "focus prime reverted from OnDemand to Exclusive".to_owned(),
                    ));
                }
            }
            ShellCoreAction::BackdropClick { x, y } => {
                let outcome = app.popups.handle_backdrop_click(x, y);
                if let Some(rect) = app.popups.active_rect() {
                    if rect.contains(x, y) && outcome != BackdropClickOutcome::InsideCard {
                        app.invariant_err = Some((
                            "backdrop-inside-card".to_owned(),
                            format!("click ({x},{y}) inside {rect:?} returned {outcome:?}"),
                        ));
                    }
                } else if outcome != BackdropClickOutcome::Dismiss {
                    app.invariant_err = Some((
                        "backdrop-inactive-dismiss".to_owned(),
                        format!("inactive popup backdrop click returned {outcome:?}"),
                    ));
                }
            }
            ShellCoreAction::CyclePanel(forward) => {
                if let Some(next) = app.popups.cycle_same_section_panel(forward)
                    && Some(next.owner_id.as_str()) == app.popups.active_popout_owner()
                {
                    app.invariant_err = Some((
                        "cycle-panel-advances".to_owned(),
                        format!("cycle_same_section_panel returned same owner {}", next.owner_id),
                    ));
                }
            }
            ShellCoreAction::DismissPopout => {
                let _ = app.popups.dismiss();
            }
            ShellCoreAction::DismissIfOwner(owner) => {
                let _ = app.popups.dismiss_if_owner(&owner);
            }
            ShellCoreAction::DismissForMonitor(gid) => {
                let _ = app.popups.dismiss_for_monitor(gid);
            }
            ShellCoreAction::CheckPlacement {
                edge,
                thickness,
                fx,
                fy,
                floating,
                mon_w,
                mon_h,
            } => {
                let e = edge_from_u8(edge);
                let placement = SurfacePlacement::Bar {
                    edge: e,
                    thickness,
                    floating_margin_x: fx,
                    floating_margin_y: fy,
                };
                let rect = placement.resolve_rect((mon_w, mon_h), floating);
                if !rect.x.is_finite()
                    || !rect.y.is_finite()
                    || !rect.width.is_finite()
                    || !rect.height.is_finite()
                    || rect.width < 1.0
                    || rect.height < 1.0
                {
                    app.invariant_err = Some((
                        "placement-rect-valid".to_owned(),
                        format!("invalid resolve_rect {rect:?}"),
                    ));
                } else if mon_w.is_finite()
                    && mon_w >= 1.0
                    && mon_h.is_finite()
                    && mon_h >= 1.0
                    && (rect.x < -1e-3
                        || rect.y < -1e-3
                        || rect.x + rect.width > mon_w + 1e-2
                        || rect.y + rect.height > mon_h + 1e-2)
                {
                    let is_known_top_left_margin = floating
                        && matches!(e, BarEdge::Top | BarEdge::Left)
                        && ((matches!(e, BarEdge::Top) && fy > mon_h - rect.height + 1e-2)
                            || (matches!(e, BarEdge::Left) && fx > mon_w - rect.width + 1e-2));
                    let tag = if is_known_top_left_margin {
                        "known:surface-bar-resolve-rect-unclamped-margin"
                    } else {
                        "placement-within-output"
                    };
                    app.invariant_err = Some((
                        tag.to_owned(),
                        format!(
                            "Bar({e:?}, t={thickness}, fx={fx}, fy={fy}, floating={floating}) on ({mon_w}x{mon_h}) resolved outside output: {rect:?}"
                        ),
                    ));
                }

                // Also check bar_surface_origin_with_bleed & compute_popup_rect finiteness.
                let (ox, oy) = bar_surface_origin_with_bleed(
                    e,
                    thickness,
                    floating.then_some((fx, fy)),
                    (mon_w, mon_h),
                    12.0,
                );
                if !ox.is_finite() || !oy.is_finite() || ox < 0.0 || oy < 0.0 {
                    app.invariant_err = Some((
                        "bar-origin-finite".to_owned(),
                        format!("bar_surface_origin_with_bleed gave ({ox}, {oy})"),
                    ));
                }
                let popup = compute_popup_rect(rect, (300.0, 200.0), e, thickness, 8.0, (mon_w, mon_h));
                if !popup.x.is_finite()
                    || !popup.y.is_finite()
                    || !popup.width.is_finite()
                    || !popup.height.is_finite()
                {
                    app.invariant_err = Some((
                        "popup-rect-finite".to_owned(),
                        format!("compute_popup_rect non-finite: {popup:?}"),
                    ));
                }
                let info = OutputInfo::new(1, "", mon_w, mon_h, 1.25, 60_000);
                if info.connector_name.is_empty() || info.scale_120() == 0 {
                    app.invariant_err = Some((
                        "output-info-normalized".to_owned(),
                        format!("invalid OutputInfo: {info:?}"),
                    ));
                }
            }
            ShellCoreAction::CheckTooltipRect {
                is_panel,
                edge,
                ax,
                ay,
                mon_w,
                mon_h,
            } => {
                let anchor = LogicalRect {
                    x: ax,
                    y: ay,
                    width: 30.0,
                    height: 24.0,
                };
                let r = if is_panel {
                    compute_panel_tooltip_rect(anchor, (120.0, 28.0), (mon_w, mon_h), TOOLTIP_OFFSET_PX)
                } else {
                    compute_tooltip_rect(
                        anchor,
                        (120.0, 28.0),
                        edge_from_u8(edge),
                        (mon_w, mon_h),
                        TOOLTIP_OFFSET_PX,
                    )
                };
                if !r.x.is_finite()
                    || !r.y.is_finite()
                    || !r.width.is_finite()
                    || !r.height.is_finite()
                    || r.width <= 0.0
                    || r.height <= 0.0
                {
                    app.invariant_err = Some((
                        "tooltip-rect-finite".to_owned(),
                        format!("tooltip rect non-finite/degenerate: {r:?}"),
                    ));
                }
            }
            ShellCoreAction::PanelSetViewport { w, h, scale } => {
                app.runtime.set_viewport((w, h), scale);
            }
            ShellCoreAction::PanelStepFrame { dt, ack_done } => {
                let _ = app.runtime.update_state(|c, _| {
                    *c = c.wrapping_add(1);
                    true
                });
                match app.runtime.step_frame(dt, PanelGlassSpec::default()) {
                    Ok(Some(meta)) => {
                        if meta.frame_seq <= app.last_frame_seq {
                            app.invariant_err = Some((
                                "panel-frame-seq-monotonic".to_owned(),
                                format!(
                                    "frame_seq {} did not advance past {}",
                                    meta.frame_seq, app.last_frame_seq
                                ),
                            ));
                        }
                        app.last_frame_seq = meta.frame_seq;
                        if ack_done {
                            app.runtime.on_frame_done(meta.slot_idx, meta.frame_seq);
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        app.invariant_err = Some((
                            "panel-step-frame-ok".to_owned(),
                            format!("step_frame failed: {e}"),
                        ));
                    }
                }
            }
            ShellCoreAction::PanelForceResync => {
                app.runtime.force_full_atlas_resync();
                let _ = app.runtime.take_ring_reattach();
            }
        }

        // Cross-cutting invariants after every step:
        // 1. TooltipManager visibility agrees with visible_request() and active_rect().
        let vis = app.tooltips.is_visible();
        if vis != app.tooltips.visible_request().is_some() {
            app.invariant_err = Some((
                "tooltip-visible-request-agrees".to_owned(),
                format!("is_visible={vis} disagrees with visible_request()"),
            ));
        }
        if vis != app.tooltips.active_rect().is_some() {
            app.invariant_err = Some((
                "tooltip-visible-rect-agrees".to_owned(),
                format!("is_visible={vis} disagrees with active_rect()"),
            ));
        }

        // 2. PopupCoordinator single-active consistency.
        if app.popups.active().is_some() != app.popups.active_popout_owner().is_some()
            || app.popups.active().is_some() != app.popups.active_rect().is_some()
        {
            app.invariant_err = Some((
                "popup-active-consistency".to_owned(),
                "PopupCoordinator active/owner/rect out of sync".to_owned(),
            ));
        }

        // 3. CpuPanelRuntime always keeps FontSmoothing::Off.
        if app.runtime.font_smoothing() != FontSmoothing::Off {
            app.invariant_err = Some((
                "panel-font-smoothing-off".to_owned(),
                "CpuPanelRuntime lost FontSmoothing::Off".to_owned(),
            ));
        }

        });
        Ok(())
    }

    fn observe(&self, app: &LocalBox<ShellCoreApp>, _ctx: &HostCtx) -> Option<ShellCoreSnap> {
        app.exec(|app| {
            Some(ShellCoreSnap {
                cutouts_len: app.cutouts.len(),
                tooltip_visible: app.tooltips.is_visible(),
                active_popout: app.popups.active_popout_owner().map(str::to_owned),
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

    fn state(&self) -> () {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<ShellCoreAction>> {
        vec![
            Choice::exact(ShellCoreAction::CutoutInsert {
                connector: "eDP-1".to_owned(),
                height: 36.0,
                edge: 0,
                floor: None,
            }),
            Choice::exact(ShellCoreAction::CutoutInsert {
                connector: "*".to_owned(),
                height: 28.0,
                edge: 0,
                floor: Some(32.0),
            }),
            Choice::exact(ShellCoreAction::CutoutQuery {
                connector: "eDP-1".to_owned(),
                bar_edge: 0,
                bar_size: 30.0,
            }),
            Choice::exact(ShellCoreAction::CutoutQuery {
                connector: "DP-99".to_owned(),
                bar_edge: 0,
                bar_size: -10.0,
            })
            .weight(2),
            Choice::exact(ShellCoreAction::CutoutFromJson(
                r#"{"cutouts":[{"output":"eDP-1","height":38}]}"#.to_owned(),
            )),
            Choice::exact(ShellCoreAction::CutoutFromJson("invalid".to_owned())),
            Choice::exact(ShellCoreAction::TooltipEnter {
                owner_id: "ws-1".to_owned(),
                text: "Workspace 1".to_owned(),
                is_panel: false,
                edge: 0,
                mon_gid: Some(1),
            })
            .weight(2),
            Choice::exact(ShellCoreAction::TooltipEnter {
                owner_id: "ws-2".to_owned(),
                text: "Workspace 2".to_owned(),
                is_panel: false,
                edge: 0,
                mon_gid: Some(1),
            })
            .weight(2),
            Choice::exact(ShellCoreAction::TooltipEnter {
                owner_id: "ws-3".to_owned(),
                text: "   ".to_owned(),
                is_panel: false,
                edge: 0,
                mon_gid: Some(1),
            }),
            Choice::exact(ShellCoreAction::TooltipHeartbeat("ws-1".to_owned())),
            Choice::exact(ShellCoreAction::TooltipLeave("ws-1".to_owned())),
            Choice::exact(ShellCoreAction::TooltipLeave("ws-2".to_owned())),
            Choice::exact(ShellCoreAction::TooltipTick(
                TOOLTIP_INITIAL_DELAY.as_millis() as u64,
            ))
            .weight(2),
            Choice::exact(ShellCoreAction::TooltipTick(150)),
            Choice::exact(ShellCoreAction::TooltipWatchdog {
                advance_ms: TOOLTIP_WATCHDOG_INTERVAL.as_millis() as u64,
                hover_alive: true,
            }),
            Choice::exact(ShellCoreAction::TooltipWatchdog {
                advance_ms: 50,
                hover_alive: false,
            }),
            Choice::exact(ShellCoreAction::TooltipSyncText {
                owner_id: "ws-1".to_owned(),
                new_text: "Updated 1".to_owned(),
                is_panel: false,
                mon_gid: Some(1),
            }),
            Choice::exact(ShellCoreAction::TooltipSyncText {
                owner_id: "ws-1".to_owned(),
                new_text: "  ".to_owned(),
                is_panel: false,
                mon_gid: Some(1),
            }),
            Choice::exact(ShellCoreAction::TooltipDismiss {
                preserve_warm: true,
            }),
            Choice::exact(ShellCoreAction::TooltipDismiss {
                preserve_warm: false,
            }),
            Choice::exact(ShellCoreAction::RegisterBarTarget {
                owner_id: "network".to_owned(),
                section: 4,
                order: 0,
                x: 1700.0,
                has_panel: true,
                mon_gid: Some(1),
            })
            .weight(2),
            Choice::exact(ShellCoreAction::RegisterBarTarget {
                owner_id: "audio".to_owned(),
                section: 4,
                order: 1,
                x: 1750.0,
                has_panel: true,
                mon_gid: Some(1),
            })
            .weight(2),
            Choice::exact(ShellCoreAction::RegisterBarTarget {
                owner_id: "clock".to_owned(),
                section: 2,
                order: 0,
                x: 900.0,
                has_panel: true,
                mon_gid: Some(2),
            }),
            Choice::exact(ShellCoreAction::ClearBarTargets(Some(1))),
            Choice::exact(ShellCoreAction::RequestPopupCard {
                owner_id: "network".to_owned(),
                section: 4,
                mon_gid: Some(1),
                toggle_if_same: true,
            })
            .weight(2),
            Choice::exact(ShellCoreAction::RequestKeyboardPanel {
                owner_id: "audio".to_owned(),
                section: 4,
                mon_gid: Some(1),
                prime_ms: FOCUS_PRIME_DURATION.as_millis() as u64,
                toggle_if_same: true,
            })
            .weight(2),
            Choice::exact(ShellCoreAction::AdvanceFocusPrime(40)),
            Choice::exact(ShellCoreAction::AdvanceFocusPrime(100)),
            Choice::exact(ShellCoreAction::BackdropClick { x: 1710.0, y: 12.0 }),
            Choice::exact(ShellCoreAction::BackdropClick {
                x: 1650.0,
                y: 100.0,
            }),
            Choice::exact(ShellCoreAction::BackdropClick { x: 100.0, y: 500.0 }),
            Choice::exact(ShellCoreAction::CyclePanel(true)),
            Choice::exact(ShellCoreAction::CyclePanel(false)),
            Choice::exact(ShellCoreAction::DismissPopout),
            Choice::exact(ShellCoreAction::DismissIfOwner("audio".to_owned())),
            Choice::exact(ShellCoreAction::DismissForMonitor(1)),
            Choice::exact(ShellCoreAction::CheckPlacement {
                edge: 0,
                thickness: 32.0,
                fx: 12.0,
                fy: 8.0,
                floating: true,
                mon_w: 1920.0,
                mon_h: 1080.0,
            }),
            Choice::exact(ShellCoreAction::CheckPlacement {
                edge: 0,
                thickness: 40.0,
                fx: 100.0,
                fy: 500.0,
                floating: true,
                mon_w: 800.0,
                mon_h: 400.0,
            })
            .weight(2),
            Choice::exact(ShellCoreAction::CheckPlacement {
                edge: 2,
                thickness: 40.0,
                fx: 500.0,
                fy: 20.0,
                floating: true,
                mon_w: 400.0,
                mon_h: 600.0,
            }),
            Choice::exact(ShellCoreAction::CheckTooltipRect {
                is_panel: false,
                edge: 0,
                ax: 10.0,
                ay: 0.0,
                mon_w: 800.0,
                mon_h: 600.0,
            }),
            Choice::exact(ShellCoreAction::CheckTooltipRect {
                is_panel: true,
                edge: 1,
                ax: 780.0,
                ay: 590.0,
                mon_w: 800.0,
                mon_h: 600.0,
            }),
            Choice::exact(ShellCoreAction::PanelSetViewport {
                w: 400.0,
                h: 300.0,
                scale: 1.5,
            }),
            Choice::exact(ShellCoreAction::PanelSetViewport {
                w: -10.0,
                h: 0.0,
                scale: -1.0,
            }),
            Choice::exact(ShellCoreAction::PanelStepFrame {
                dt: 0.016,
                ack_done: true,
            }),
            Choice::exact(ShellCoreAction::PanelStepFrame {
                dt: -1.0,
                ack_done: false,
            }),
            Choice::exact(ShellCoreAction::PanelForceResync),
        ]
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
