// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use kylver_compositor::state::ClientState;
use kylver_core::{Action, CloseOverviewMode, OutputId, Rect, Size, WindowId};
use kylver_protocol::ipc::OutputSummary;
use kylver_ssd::{SsdInsets, SsdNegotiationPolicy};
use smithay::backend::input::{ButtonState, KeyState, Keycode};
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Logical, Point};
use smithay::wayland::seat::WaylandFocus;
use tear_host::Failure;
use wayland_client::Proxy;
use wayland_client::protocol::wl_data_source::WlDataSource;
use wayland_client::protocol::wl_region::WlRegion;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::ext::idle_notify::v1::client::ext_idle_notification_v1::ExtIdleNotificationV1;
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1;
use wayland_protocols::wp::pointer_constraints::zv1::client::{
    zwp_confined_pointer_v1::ZwpConfinedPointerV1, zwp_locked_pointer_v1::ZwpLockedPointerV1,
    zwp_pointer_constraints_v1::Lifetime,
};

use super::client::{
    LockerClient, PortalIcClient, ShmBuf, SubsurfaceHandle, ToplevelHandle, WarpClient,
    pump_clients,
};
use super::probes;
use super::{
    ClientKind, CoordKind, FocusTargetKind, PointerWarpSnap, SerialKind, SurfaceTarget, WarpAction,
    WarpProbeKind,
};
use kylver_tear_support::wire::IsolatedCompositor;

pub(crate) const OUT_W: i32 = 1280;
pub(crate) const OUT_H: i32 = 720;
pub(crate) const BTN_LEFT: u32 = 0x110;
pub(crate) const KEY_A: u32 = 30;
pub(crate) const WIN_A_BUF: (i32, i32) = (440, 330);
pub(crate) const WIN_A_GEO: (i32, i32, i32, i32) = (16, 12, 400, 300);
pub(crate) const SUB_A_OFF: (i32, i32) = (30, 40);
pub(crate) const SUB_A_SZ: (i32, i32) = (140, 100);
pub(crate) const POPUP_A_ANCHOR: (i32, i32, i32, i32) = (40, 220, 40, 20);
pub(crate) const POPUP_A_SZ: (i32, i32) = (120, 80);
pub(crate) const POPUP_A_GEO_LOC: (i32, i32) = (10, 8);
pub(crate) const WIN_B_BUF: (i32, i32) = (360, 260);
pub(crate) const WIN_B_GEO: (i32, i32, i32, i32) = (0, 0, 360, 260);
pub(crate) const SANDBOX_BUF: (i32, i32) = (300, 200);
pub(crate) const SANDBOX_GEO: (i32, i32, i32, i32) = (0, 0, 300, 200);

pub(crate) fn new_dual_output_comp(name: &str) -> Result<IsolatedCompositor, Failure> {
    let mut comp = IsolatedCompositor::new(name, Size::new(OUT_W, OUT_H), None)?;
    // Physical 1440x2560 at 2x scale rotated 90 degrees -> logical 1280x720 at x=1280.
    let _ = comp.state.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        width: 1440,
        height: 2560,
        refresh_mhz: 60_000,
        scale_120: 240,
        transform: 1,
        x: OUT_W,
        y: 0,
        enabled: true,
        ..OutputSummary::default()
    });
    Ok(comp)
}

pub(crate) fn map_win_with_id(
    comp: &mut IsolatedCompositor,
    client: &mut WarpClient,
    buf: (i32, i32),
    geo: (i32, i32, i32, i32),
) -> Result<(ToplevelHandle, WindowId), Failure> {
    let before: BTreeSet<WindowId> = comp.state.windows.keys().copied().collect();
    let handle = client.map_toplevel(comp, buf, geo);
    let win_id = comp
        .state
        .windows
        .keys()
        .copied()
        .find(|id| !before.contains(id))
        .ok_or_else(|| Failure::assert("window-map", "mapped window id missing"))?;
    Ok((handle, win_id))
}

pub(crate) fn window_root_origin(
    comp: &IsolatedCompositor,
    win_id: WindowId,
) -> Point<f64, Logical> {
    let win = comp.state.core.window(win_id).expect("window state");
    let pose = comp
        .state
        .visual_pose(win_id)
        .unwrap_or_else(|| win.desired_pose.clone());
    let insets: SsdInsets = kylver_compositor::ssd_input::window_content_insets(
        &comp.state,
        win_id,
        SsdNegotiationPolicy::default(),
    );
    let wl = comp
        .state
        .windows
        .get(&win_id)
        .and_then(|w| w.wl_surface())
        .expect("wl surface");
    let geo_off = kylver_compositor::state::window_geometry_offset(&wl);
    (
        f64::from((pose.rect.x + insets.left).round() as i32 - geo_off.x),
        f64::from((pose.rect.y + insets.top).round() as i32 - geo_off.y),
    )
        .into()
}

pub(crate) fn point_close(a: Point<f64, Logical>, b: (f64, f64), tol: f64) -> bool {
    (a.x - b.0).abs() <= tol && (a.y - b.1).abs() <= tol
}

pub(crate) fn server_surface_matches(
    server_wl: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    client: &WarpClient,
    client_wl: &WlSurface,
) -> bool {
    server_wl.client().map(|c| c.id()) == Some(client.server.id())
        && server_wl.id().protocol_id() == client_wl.id().protocol_id()
}

pub struct PointerWarpApp {
    pub comp: IsolatedCompositor,
    _out2: OutputId,
    client_a: WarpClient,
    client_b: WarpClient,
    sandbox: WarpClient,
    locker: LockerClient,
    portal_ic: PortalIcClient,
    win_a: Option<ToplevelHandle>,
    win_a_id: WindowId,
    sub_a: Option<SubsurfaceHandle>,
    sibling_a: Option<ToplevelHandle>,
    win_b: Option<ToplevelHandle>,
    win_b_id: WindowId,
    sandbox_win: Option<ToplevelHandle>,
    sandbox_win_id: WindowId,
    cursor_a: Option<(WlSurface, ShmBuf)>,
    input_region_a: Option<WlRegion>,
    lock_a: Option<ZwpLockedPointerV1>,
    confine_a: Option<(ZwpConfinedPointerV1, Option<WlRegion>)>,
    inhibit_a: Option<ZwpKeyboardShortcutsInhibitorV1>,
    idle_notif: Option<ExtIdleNotificationV1>,
    dnd_source: Option<WlDataSource>,
    overlap_b: bool,
    edge_a: bool,
    seam_a: bool,
    implicit_grab: bool,
    compositor_grab: bool,
    session_locked: bool,
    input_capture_active: bool,
    time_ms: u32,
    pub err: Option<Failure>,
}

impl PointerWarpApp {
    pub fn open() -> Result<Self, Failure> {
        let mut comp = new_dual_output_comp("kylver-tear-pointer-warp")?;
        let out1 = comp
            .state
            .primary_output()
            .ok_or_else(|| Failure::assert("out1-missing", "primary output missing"))?
            .id;
        let out2 = comp
            .state
            .outputs
            .iter()
            .find(|o| o.id != out1)
            .ok_or_else(|| Failure::assert("out2-missing", "DP-2 output missing"))?
            .id;

        let mut client_a = WarpClient::connect(&mut comp, ClientState::default());
        let mut client_b = WarpClient::connect(&mut comp, ClientState::default());
        let mut sandbox =
            WarpClient::connect_sandboxed(&mut comp, &mut client_a, "org.tear.WarpSandbox");
        let locker = LockerClient::connect(&mut comp);
        let portal_ic = PortalIcClient::connect(&mut comp);

        let (win_a, win_a_id) = map_win_with_id(&mut comp, &mut client_a, WIN_A_BUF, WIN_A_GEO)?;
        let sub_a =
            client_a.create_subsurface(&mut comp, &win_a.surface, SUB_A_OFF, Some(SUB_A_SZ));
        let (sibling_a, sibling_a_id) =
            map_win_with_id(&mut comp, &mut client_a, (280, 200), (0, 0, 280, 200))?;
        let (win_b, win_b_id) = map_win_with_id(&mut comp, &mut client_b, WIN_B_BUF, WIN_B_GEO)?;
        let (sandbox_win, sandbox_win_id) =
            map_win_with_id(&mut comp, &mut sandbox, SANDBOX_BUF, SANDBOX_GEO)?;

        comp.state.dispatch(Action::SetFloatingRect {
            id: win_a_id,
            rect: Rect::new(100.0, 100.0, 400.0, 300.0),
        });
        comp.state.dispatch(Action::SetFloatingRect {
            id: sibling_a_id,
            rect: Rect::new(60.0, 440.0, 280.0, 200.0),
        });
        comp.state.dispatch(Action::SetFloatingRect {
            id: win_b_id,
            rect: Rect::new(640.0, 100.0, 360.0, 260.0),
        });
        comp.state.dispatch(Action::SetFloatingRect {
            id: sandbox_win_id,
            rect: Rect::new(640.0, 420.0, 300.0, 200.0),
        });
        comp.state.dispatch(Action::FocusWindow { id: win_a_id });
        comp.settle_animations();

        let origin_a = window_root_origin(&comp, win_a_id);
        comp.state
            .apply_pointer_motion((origin_a.x + 25.0, origin_a.y + 25.0).into(), 10);
        pump_clients(&mut comp, &mut [&mut client_a, &mut client_b, &mut sandbox]);
        let serial = client_a
            .data
            .last_enter_serial
            .ok_or_else(|| Failure::assert("init-enter", "missing initial win_a enter serial"))?;
        let cursor_a = client_a.set_cursor_surface(&mut comp, serial);

        Ok(Self {
            comp,
            _out2: out2,
            client_a,
            client_b,
            sandbox,
            locker,
            portal_ic,
            win_a: Some(win_a),
            win_a_id,
            sub_a: Some(sub_a),
            sibling_a: Some(sibling_a),
            win_b: Some(win_b),
            win_b_id,
            sandbox_win: Some(sandbox_win),
            sandbox_win_id,
            cursor_a: Some(cursor_a),
            input_region_a: None,
            lock_a: None,
            confine_a: None,
            inhibit_a: None,
            idle_notif: None,
            dnd_source: None,
            overlap_b: false,
            edge_a: false,
            seam_a: false,
            implicit_grab: false,
            compositor_grab: false,
            session_locked: false,
            input_capture_active: false,
            time_ms: 100,
            err: None,
        })
    }

    pub fn step(&mut self, action: WarpAction) {
        self.err = None;
        self.time_ms = self.time_ms.wrapping_add(16);
        self.dispatch_action(action);
        self.pump_all();
        if self.err.is_none() {
            self.err = self.check_global_invariants();
        }
    }

    pub fn snapshot(&self) -> PointerWarpSnap {
        PointerWarpSnap {
            pointer_x: self.comp.state.pointer_location.x.round() as i32,
            pointer_y: self.comp.state.pointer_location.y.round() as i32,
            has_focus: self.comp.state.pointer.current_focus().is_some(),
            pointer_grabbed: self.comp.state.pointer.is_grabbed(),
            locked_constraint: self.lock_a.is_some() && self.client_a.data.locked,
            confined_constraint: self.confine_a.is_some() && self.client_a.data.confined,
            overlap_b: self.overlap_b,
            edge_a: self.edge_a,
            seam_a: self.seam_a,
            overview_active: self.comp.state.core.is_overview_active(),
            session_locked: self.session_locked,
            dnd_active: self.comp.state.dnd_active,
            compositor_grab: self.compositor_grab,
            input_capture_active: self.input_capture_active,
            shortcut_inhibited: self.inhibit_a.is_some() && self.client_a.data.inhibited,
        }
    }

    fn pump_all(&mut self) {
        pump_clients(
            &mut self.comp,
            &mut [&mut self.client_a, &mut self.client_b, &mut self.sandbox],
        );
        self.locker.pump(&mut self.comp);
        self.portal_ic.pump(&mut self.comp);
    }

    fn set_error(&mut self, label: &'static str, msg: impl Into<String>) {
        if self.err.is_none() {
            self.err = Some(Failure::assert(label, msg.into()));
        }
    }

    fn reset_client_step_counters(&mut self) {
        self.client_a.data.reset_step_counters();
        self.client_b.data.reset_step_counters();
        self.sandbox.data.reset_step_counters();
    }

    fn reposition_win_a(&mut self) {
        let out1 = self.comp.state.primary_output().map(|o| o.id);
        let target_out = if self.edge_a { Some(self._out2) } else { out1 };
        let target_ws = target_out
            .and_then(|oid| self.comp.state.core.output(oid))
            .map_or(1, |o| o.active_workspace);
        if target_out.is_some() {
            self.comp.state.dispatch(Action::RelocateWindowToWorkspace {
                windows: vec![self.win_a_id],
                output: target_out,
                workspace: target_ws,
                restore_focus: None,
                restore_fullscreen: Box::new([]),
                restore_last_fullscreen_focus: None,
                restore_maximized: Box::new([]),
                restore_last_maximized_focus: None,
            });
        }
        let rect = if self.edge_a {
            Rect::new(2360.0, 100.0, 400.0, 300.0)
        } else if self.seam_a {
            Rect::new(1100.0, 100.0, 400.0, 300.0)
        } else {
            Rect::new(100.0, 100.0, 400.0, 300.0)
        };
        self.comp.state.dispatch(Action::SetFloatingRect {
            id: self.win_a_id,
            rect,
        });
        if self.overlap_b {
            if target_out.is_some() {
                self.comp.state.dispatch(Action::RelocateWindowToWorkspace {
                    windows: vec![self.win_b_id],
                    output: target_out,
                    workspace: target_ws,
                    restore_focus: None,
                    restore_fullscreen: Box::new([]),
                    restore_last_fullscreen_focus: None,
                    restore_maximized: Box::new([]),
                    restore_last_maximized_focus: None,
                });
            }
            self.comp.state.dispatch(Action::SetFloatingRect {
                id: self.win_b_id,
                rect: Rect::new(rect.x + 160.0, rect.y + 40.0, 360.0, 260.0),
            });
            self.comp
                .state
                .dispatch(Action::FocusWindow { id: self.win_b_id });
        } else {
            if out1.is_some() {
                self.comp.state.dispatch(Action::RelocateWindowToWorkspace {
                    windows: vec![self.win_b_id],
                    output: out1,
                    workspace: 1,
                    restore_focus: None,
                    restore_fullscreen: Box::new([]),
                    restore_last_fullscreen_focus: None,
                    restore_maximized: Box::new([]),
                    restore_last_maximized_focus: None,
                });
            }
            self.comp.state.dispatch(Action::SetFloatingRect {
                id: self.win_b_id,
                rect: Rect::new(640.0, 100.0, 360.0, 260.0),
            });
        }
        self.comp.settle_animations();
    }

    fn dispatch_action(&mut self, action: WarpAction) {
        match action {
            WarpAction::Focus { target } => self.do_focus(target),
            WarpAction::Warp {
                caller,
                surface,
                coord,
                serial,
            } => self.do_warp(caller, surface, coord, serial),
            WarpAction::TogglePopupA => {
                if let Some(win_a) = self.win_a.as_mut() {
                    if let Some(popup) = win_a.popup.take() {
                        if self.client_a.data.entered_surface.as_ref() == Some(&popup.surface.id())
                        {
                            self.client_a.data.destroyed_entered_surface = Some(popup.surface.id());
                        }
                        popup.destroy();
                    } else {
                        let popup = self.client_a.attach_popup(
                            &mut self.comp,
                            &win_a.xdg_surface,
                            POPUP_A_ANCHOR,
                            POPUP_A_SZ,
                            POPUP_A_GEO_LOC,
                        );
                        win_a.popup = Some(popup);
                    }
                }
            }
            WarpAction::ToggleOverlapB => {
                self.overlap_b = !self.overlap_b;
                self.reposition_win_a();
            }
            WarpAction::ToggleInputRegionA => {
                let Some(win_a) = self.win_a.as_ref() else {
                    return;
                };
                if let Some(old) = self.input_region_a.take() {
                    win_a.surface.set_input_region(None);
                    old.destroy();
                } else {
                    let qh = self.client_a.handle();
                    let reg = self
                        .client_a
                        .data
                        .compositor
                        .as_ref()
                        .expect("compositor")
                        .create_region(&qh, ());
                    reg.add(0, 0, 260, 260);
                    win_a.surface.set_input_region(Some(&reg));
                    self.input_region_a = Some(reg);
                }
                win_a.surface.commit();
            }
            WarpAction::ToggleEdgePositionA => {
                self.edge_a = !self.edge_a;
                self.reposition_win_a();
            }
            WarpAction::ToggleMultiMonitorSeamA => {
                self.seam_a = !self.seam_a;
                self.reposition_win_a();
            }
            WarpAction::ToggleLockA => {
                if let Some(lock) = self.lock_a.take() {
                    lock.destroy();
                } else if !self.session_locked
                    && !self.comp.state.core.is_overview_active()
                    && !self.comp.state.pointer.is_grabbed()
                {
                    if let Some((c, reg)) = self.confine_a.take() {
                        c.destroy();
                        if let Some(r) = reg {
                            r.destroy();
                        }
                    }
                    let qh = self.client_a.handle();
                    let lock = self
                        .client_a
                        .data
                        .constraints
                        .as_ref()
                        .expect("constraints")
                        .lock_pointer(
                            &self.win_a.as_ref().expect("win_a").surface,
                            self.client_a.data.pointer.as_ref().expect("pointer"),
                            None,
                            Lifetime::Persistent,
                            &qh,
                            (),
                        );
                    self.lock_a = Some(lock);
                }
            }
            WarpAction::ToggleConfineA { with_region } => {
                if let Some((c, reg)) = self.confine_a.take() {
                    c.destroy();
                    if let Some(r) = reg {
                        r.destroy();
                    }
                } else if !self.session_locked
                    && !self.comp.state.core.is_overview_active()
                    && !self.comp.state.pointer.is_grabbed()
                {
                    if let Some(lock) = self.lock_a.take() {
                        lock.destroy();
                    }
                    let qh = self.client_a.handle();
                    let reg = with_region.then(|| {
                        let r = self
                            .client_a
                            .data
                            .compositor
                            .as_ref()
                            .expect("compositor")
                            .create_region(&qh, ());
                        r.add(10, 10, 220, 220);
                        r
                    });
                    let confine = self
                        .client_a
                        .data
                        .constraints
                        .as_ref()
                        .expect("constraints")
                        .confine_pointer(
                            &self.win_a.as_ref().expect("win_a").surface,
                            self.client_a.data.pointer.as_ref().expect("pointer"),
                            reg.as_ref(),
                            Lifetime::Persistent,
                            &qh,
                            (),
                        );
                    self.confine_a = Some((confine, reg));
                }
            }
            WarpAction::ToggleImplicitGrab => {
                if self.implicit_grab {
                    self.comp.state.apply_pointer_button(
                        BTN_LEFT,
                        ButtonState::Released,
                        self.time_ms,
                    );
                    self.implicit_grab = false;
                } else if !self.session_locked
                    && !self.comp.state.core.is_overview_active()
                    && !self.comp.state.dnd_active
                    && !self.compositor_grab
                    && !self.input_capture_active
                    && self.comp.state.pointer.current_focus().is_some()
                {
                    self.comp.state.apply_pointer_button(
                        BTN_LEFT,
                        ButtonState::Pressed,
                        self.time_ms,
                    );
                    self.implicit_grab = true;
                }
            }
            WarpAction::ToggleShortcutInhibit => {
                if let Some(inh) = self.inhibit_a.take() {
                    inh.destroy();
                } else if !self.session_locked && !self.comp.state.core.is_overview_active() {
                    self.comp
                        .state
                        .dispatch(Action::FocusWindow { id: self.win_a_id });
                    self.pump_all();
                    let qh = self.client_a.handle();
                    let inh = self
                        .client_a
                        .data
                        .inhibit_mgr
                        .as_ref()
                        .expect("inhibit_mgr")
                        .inhibit_shortcuts(
                            &self.win_a.as_ref().expect("win_a").surface,
                            self.client_a.data.seat.as_ref().expect("seat"),
                            &qh,
                            (),
                        );
                    self.inhibit_a = Some(inh);
                }
            }
            WarpAction::ToggleOverview => {
                if self.comp.state.core.is_overview_active() {
                    self.comp.state.dispatch(Action::CloseOverview {
                        mode: CloseOverviewMode::Cancel,
                    });
                } else if !self.session_locked {
                    self.comp.state.dispatch(Action::ToggleOverview);
                }
            }
            WarpAction::ToggleCompositorGrab => {
                if self.compositor_grab {
                    self.comp.state.dispatch(Action::CancelGrab);
                    self.compositor_grab = false;
                } else if !self.session_locked && !self.comp.state.core.is_overview_active() {
                    let cur = self.comp.state.pointer_location;
                    self.comp.state.dispatch(Action::BeginMove {
                        window: self.win_a_id,
                        pointer: (cur.x as f32, cur.y as f32),
                    });
                    self.compositor_grab = self.comp.state.core.active_grab().is_some();
                }
            }
            WarpAction::ToggleDndGrab => {
                if self.comp.state.dnd_active {
                    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                    self.comp.state.cancel_dnd(serial, self.time_ms);
                    if let Some(src) = self.dnd_source.take() {
                        src.destroy();
                    }
                    self.implicit_grab = false;
                } else if !self.session_locked
                    && !self.comp.state.core.is_overview_active()
                    && !self.compositor_grab
                    && !self.input_capture_active
                {
                    self.do_focus(FocusTargetKind::WinA);
                    self.pump_all();
                    self.comp.state.apply_pointer_button(
                        BTN_LEFT,
                        ButtonState::Pressed,
                        self.time_ms,
                    );
                    self.pump_all();
                    if let Some(serial) = self.client_a.data.last_button_serial {
                        let surf = self.win_a.as_ref().expect("win_a").surface.clone();
                        let src = self
                            .client_a
                            .start_dummy_drag(&mut self.comp, &surf, serial);
                        self.dnd_source = Some(src);
                        self.implicit_grab = false;
                    } else {
                        self.comp.state.apply_pointer_button(
                            BTN_LEFT,
                            ButtonState::Released,
                            self.time_ms + 1,
                        );
                    }
                }
            }
            WarpAction::ToggleSessionLock => {
                if self.session_locked {
                    self.locker.unlock(&mut self.comp);
                    self.session_locked = false;
                } else {
                    self.session_locked = self.locker.lock(&mut self.comp);
                }
            }
            WarpAction::TogglePortalInputCapture => {
                if self.input_capture_active {
                    self.portal_ic.release_and_destroy(&mut self.comp);
                    self.input_capture_active = false;
                } else if !self.session_locked
                    && !self.comp.state.core.is_overview_active()
                    && !self.comp.state.dnd_active
                    && !self.comp.state.has_active_pointer_constraint()
                {
                    self.portal_ic.enable_top_barrier(&mut self.comp);
                    let prev = self.comp.state.pointer_location;
                    self.comp.state.pointer_location = (400.0, 5.0).into();
                    let _ = self.comp.state.apply_relative_pointer_motion(
                        (0.0, -10.0).into(),
                        (0.0, -10.0).into(),
                        self.time_ms,
                        u64::from(self.time_ms) * 1000,
                    );
                    self.input_capture_active = self.comp.state.is_input_capture_active();
                    if !self.input_capture_active {
                        self.comp.state.pointer_location = prev;
                        self.portal_ic.release_and_destroy(&mut self.comp);
                    }
                }
            }
            WarpAction::ArmIdleCheck => {
                if self.idle_notif.is_none() {
                    let qh = self.client_a.handle();
                    self.idle_notif = Some(
                        self.client_a
                            .data
                            .idle_notifier
                            .as_ref()
                            .expect("ext_idle_notifier_v1")
                            .get_idle_notification(
                                10,
                                self.client_a.data.seat.as_ref().expect("seat"),
                                &qh,
                                (),
                            ),
                    );
                    self.pump_all();
                }
                let _ = self
                    .comp
                    .state
                    .idle_tracker
                    .poll(Instant::now() + Duration::from_secs(2));
            }
            WarpAction::PressKeyForSerial => {
                if !self.session_locked && !self.comp.state.core.is_overview_active() {
                    self.comp.state.handle_key_event(
                        Keycode::new(KEY_A),
                        KeyState::Pressed,
                        self.time_ms,
                    );
                    self.comp.state.handle_key_event(
                        Keycode::new(KEY_A),
                        KeyState::Released,
                        self.time_ms + 1,
                    );
                }
            }
            WarpAction::PressButtonForSerial => {
                if !self.session_locked
                    && !self.comp.state.core.is_overview_active()
                    && !self.comp.state.dnd_active
                    && !self.implicit_grab
                {
                    self.comp.state.apply_pointer_button(
                        BTN_LEFT,
                        ButtonState::Pressed,
                        self.time_ms,
                    );
                    self.comp.state.apply_pointer_button(
                        BTN_LEFT,
                        ButtonState::Released,
                        self.time_ms + 1,
                    );
                }
            }
            WarpAction::RunProbe { kind } => {
                let failure = match kind {
                    WarpProbeKind::GlobalAndManagerDestroy => {
                        probes::probe_global_and_manager_destroy()
                    }
                    WarpProbeKind::SerialValidation => probes::probe_serial_validation(),
                    WarpProbeKind::OwnershipAndFocus => probes::probe_ownership_and_focus(),
                    WarpProbeKind::BoundsFixedInputRegionAndUnmapped => {
                        probes::probe_bounds_fixed_input_region_and_unmapped()
                    }
                    WarpProbeKind::OccludedPoints => probes::probe_occluded_points(),
                    WarpProbeKind::PopupsAndLayerSurfaces => {
                        probes::probe_popups_and_layer_surfaces()
                    }
                    WarpProbeKind::MultiMonitorScaledTransformedAndPose => {
                        probes::probe_multi_monitor_scaled_transformed_and_pose()
                    }
                    WarpProbeKind::PointerConstraints => probes::probe_pointer_constraints(),
                    WarpProbeKind::InputOwnerGatingAndSideEffects => {
                        probes::probe_input_owner_gating_and_side_effects()
                    }
                    WarpProbeKind::DisconnectCleanupAndRapidWarps => {
                        probes::probe_disconnect_cleanup_and_rapid_warps()
                    }
                    WarpProbeKind::PoseCornerPrecisionF64 => {
                        probes::probe_pose_corner_precision_f64()
                    }
                    WarpProbeKind::ConfinedFloatingSsdInsets => {
                        probes::probe_confined_floating_ssd_insets()
                    }
                    WarpProbeKind::InputRegionRoundingAndNullBufferRoot => {
                        probes::probe_input_region_rounding_and_null_buffer_root()
                    }
                };
                if let Some(f) = failure {
                    self.err = Some(f);
                }
            }
        }
    }

    fn do_focus(&mut self, target: FocusTargetKind) {
        if self.session_locked
            || self.comp.state.core.is_overview_active()
            || self.compositor_grab
            || self.comp.state.dnd_active
            || self.input_capture_active
            || self.implicit_grab
        {
            return;
        }
        let pos: Point<f64, Logical> = match target {
            FocusTargetKind::WinA => {
                let o = window_root_origin(&self.comp, self.win_a_id);
                (o.x + 25.0, o.y + 25.0).into()
            }
            FocusTargetKind::SubA => {
                let o = window_root_origin(&self.comp, self.win_a_id);
                (
                    o.x + f64::from(SUB_A_OFF.0) + 15.0,
                    o.y + f64::from(SUB_A_OFF.1) + 15.0,
                )
                    .into()
            }
            FocusTargetKind::PopupA => {
                if self.win_a.as_ref().and_then(|w| w.popup.as_ref()).is_none() {
                    return;
                }
                let o = window_root_origin(&self.comp, self.win_a_id);
                (
                    o.x + f64::from(WIN_A_GEO.0 + POPUP_A_ANCHOR.0 + 20),
                    o.y + f64::from(WIN_A_GEO.1 + POPUP_A_ANCHOR.1 + POPUP_A_ANCHOR.3 + 20),
                )
                    .into()
            }
            FocusTargetKind::WinB => {
                let o = window_root_origin(&self.comp, self.win_b_id);
                (o.x + 180.0, o.y + 120.0).into()
            }
            FocusTargetKind::SandboxWin => {
                let o = window_root_origin(&self.comp, self.sandbox_win_id);
                (o.x + 120.0, o.y + 80.0).into()
            }
            FocusTargetKind::Empty => (10.0, 10.0).into(),
        };
        let clamped = self.comp.state.clamp_pointer(pos);
        self.comp.state.apply_pointer_motion(clamped, self.time_ms);
    }

    fn resolve_target_surface(&self, surface: SurfaceTarget) -> Option<WlSurface> {
        match surface {
            SurfaceTarget::WinA => self.win_a.as_ref().map(|w| w.surface.clone()),
            SurfaceTarget::SubA => self.sub_a.as_ref().map(|s| s.surface.clone()),
            SurfaceTarget::PopupA => self
                .win_a
                .as_ref()
                .and_then(|w| w.popup.as_ref())
                .map(|p| p.surface.clone()),
            SurfaceTarget::SiblingA => self.sibling_a.as_ref().map(|w| w.surface.clone()),
            SurfaceTarget::WinB => self.win_b.as_ref().map(|w| w.surface.clone()),
            SurfaceTarget::SandboxWin => self.sandbox_win.as_ref().map(|w| w.surface.clone()),
        }
    }

    fn resolve_coords(&self, surface: SurfaceTarget, coord: CoordKind) -> (f64, f64) {
        let (w, h) = match surface {
            SurfaceTarget::WinA => (f64::from(WIN_A_BUF.0), f64::from(WIN_A_BUF.1)),
            SurfaceTarget::SubA => (f64::from(SUB_A_SZ.0), f64::from(SUB_A_SZ.1)),
            SurfaceTarget::PopupA => (
                f64::from(POPUP_A_SZ.0 + POPUP_A_GEO_LOC.0),
                f64::from(POPUP_A_SZ.1 + POPUP_A_GEO_LOC.1),
            ),
            SurfaceTarget::SiblingA => (280.0, 200.0),
            SurfaceTarget::WinB => (f64::from(WIN_B_BUF.0), f64::from(WIN_B_BUF.1)),
            SurfaceTarget::SandboxWin => (f64::from(SANDBOX_BUF.0), f64::from(SANDBOX_BUF.1)),
        };
        match coord {
            CoordKind::Inside => (w * 0.25, h * 0.25),
            CoordKind::Zero => (0.0, 0.0),
            CoordKind::MaxFixed => (w - 1.0 / 256.0, h - 1.0 / 256.0),
            CoordKind::Negative => (-1.0 / 256.0, 20.0),
            CoordKind::AtWidth => (w, 20.0),
            CoordKind::OutsideInputRegion => (320.0, 280.0),
            CoordKind::OccludedByB => (260.0, 140.0),
            CoordKind::OverSubA => (f64::from(SUB_A_OFF.0) + 40.0, f64::from(SUB_A_OFF.1) + 40.0),
            CoordKind::OutputEdge => (380.0, 140.0),
        }
    }

    fn resolve_serial(&self, caller: ClientKind, kind: SerialKind) -> u32 {
        let data = match caller {
            ClientKind::A => &self.client_a.data,
            ClientKind::B => &self.client_b.data,
            ClientKind::Sandbox => &self.sandbox.data,
        };
        match kind {
            SerialKind::Enter => data.last_enter_serial.unwrap_or(0),
            SerialKind::Zero => 0,
            SerialKind::Wrong => data.last_enter_serial.unwrap_or(1).wrapping_add(77),
            SerialKind::Button => data.last_button_serial.unwrap_or(0),
            SerialKind::Keyboard => data.last_kbd_serial.unwrap_or(0),
            SerialKind::Stale => data.stale_enter_serial.unwrap_or(0),
        }
    }

    fn do_warp(
        &mut self,
        caller: ClientKind,
        surface: SurfaceTarget,
        coord: CoordKind,
        serial_kind: SerialKind,
    ) {
        let (target_surf, serial) = match (caller, surface) {
            (
                ClientKind::B,
                SurfaceTarget::WinA
                | SurfaceTarget::SubA
                | SurfaceTarget::PopupA
                | SurfaceTarget::SiblingA
                | SurfaceTarget::SandboxWin,
            ) => (
                self.win_b.as_ref().expect("win_b").surface.clone(),
                self.client_a.data.last_enter_serial.unwrap_or(0),
            ),
            (
                ClientKind::Sandbox,
                SurfaceTarget::WinA
                | SurfaceTarget::SubA
                | SurfaceTarget::PopupA
                | SurfaceTarget::SiblingA
                | SurfaceTarget::WinB,
            ) => (
                self.sandbox_win
                    .as_ref()
                    .expect("sandbox_win")
                    .surface
                    .clone(),
                self.client_a.data.last_enter_serial.unwrap_or(0),
            ),
            (ClientKind::A, SurfaceTarget::WinB | SurfaceTarget::SandboxWin) => (
                self.win_a.as_ref().expect("win_a").surface.clone(),
                self.client_b.data.last_enter_serial.unwrap_or(0),
            ),
            _ => {
                let Some(surf) = self.resolve_target_surface(surface) else {
                    return;
                };
                (surf, self.resolve_serial(caller, serial_kind))
            }
        };
        let (x, y) = self.resolve_coords(surface, coord);
        let before_pos = self.comp.state.pointer_location;
        let before_focus_win = self.comp.state.core.focused_window();
        let before_locked = self.comp.state.is_pointer_locked();
        let before_idle_resumes = self.client_a.data.idle_resumes;
        let was_idle = self.client_a.data.idle_idled;
        let before_session_locked = self.comp.state.is_session_locked();
        let before_input_capture = self.comp.state.is_input_capture_active();
        let before_grab = self.comp.state.core.active_grab().is_some();
        let before_dnd = self.comp.state.dnd_active;
        let before_b_entered = self.client_b.data.entered_surface.clone();
        let before_ptr_client = self
            .comp
            .state
            .pointer
            .current_focus()
            .and_then(|f| f.wl_surface().and_then(|w| w.client().map(|c| c.id())));
        let before_confined = self.client_a.data.confined;
        let before_b_confined = self.client_b.data.confined;

        let target_global_if_win_a = if surface == SurfaceTarget::WinA {
            let o = window_root_origin(&self.comp, self.win_a_id);
            Some(self.comp.state.clamp_pointer((o.x + x, o.y + y).into()))
        } else {
            None
        };
        let win_a_target_occluded_by_b = self.overlap_b
            && target_global_if_win_a.is_some_and(|pt| {
                let Some(wb) = self.comp.state.core.window(self.win_b_id) else {
                    return false;
                };
                let Some(wa) = self.comp.state.core.window(self.win_a_id) else {
                    return false;
                };
                let r = wb.desired_pose.rect;
                wb.desired_pose.z_index > wa.desired_pose.z_index
                    && pt.x >= f64::from(r.x)
                    && pt.x < f64::from(r.x + r.width)
                    && pt.y >= f64::from(r.y)
                    && pt.y < f64::from(r.y + r.height)
            });

        self.reset_client_step_counters();
        match caller {
            ClientKind::A => self.client_a.data.warp_default(&target_surf, x, y, serial),
            ClientKind::B => self.client_b.data.warp_default(&target_surf, x, y, serial),
            ClientKind::Sandbox => self.sandbox.data.warp_default(&target_surf, x, y, serial),
        }
        self.pump_all();

        let after_pos = self.comp.state.pointer_location;
        let moved =
            (after_pos.x - before_pos.x).abs() > 1e-4 || (after_pos.y - before_pos.y).abs() > 1e-4;

        self.check_warp_side_effects(before_focus_win, was_idle, before_idle_resumes);
        self.check_warp_gates(
            before_session_locked,
            before_input_capture,
            before_grab,
            before_dnd,
            before_locked,
            before_pos,
            after_pos,
            moved,
        );

        let cross_client = (caller == ClientKind::B && surface != SurfaceTarget::WinB)
            || (caller == ClientKind::Sandbox && surface != SurfaceTarget::SandboxWin);
        let invalid_serial = matches!(
            serial_kind,
            SerialKind::Zero | SerialKind::Wrong | SerialKind::Button | SerialKind::Keyboard
        ) || (serial_kind == SerialKind::Stale
            && serial != self.client_a.data.last_enter_serial.unwrap_or(u32::MAX));
        if (cross_client || invalid_serial) && moved {
            self.set_error(
                "warp-unauthorized-move",
                format!(
                    "unauthorized warp moved pointer: caller={caller:?} surface={surface:?} serial={serial_kind:?} {before_pos:?}->{after_pos:?}"
                ),
            );
        }

        if caller == ClientKind::A
            && surface == SurfaceTarget::WinA
            && win_a_target_occluded_by_b
            && !before_confined
            && !self.implicit_grab
        {
            self.check_warp_occlusion_leak(
                before_b_entered.is_none(),
                before_ptr_client,
                before_b_confined,
                before_pos,
                after_pos,
                moved,
            );
        }

        if caller == ClientKind::A && surface == SurfaceTarget::WinA && before_confined {
            self.check_confined_warp_local(after_pos);
        }
    }

    fn check_warp_side_effects(
        &mut self,
        before_focus_win: Option<WindowId>,
        was_idle: bool,
        before_idle_resumes: usize,
    ) {
        if self.client_a.data.buttons != 0
            || self.client_b.data.buttons != 0
            || self.sandbox.data.buttons != 0
        {
            self.set_error("warp-fake-button", "warp emitted button event");
        }
        if self.client_a.data.rel_motions != 0
            || self.client_b.data.rel_motions != 0
            || self.sandbox.data.rel_motions != 0
        {
            self.set_error(
                "warp-bogus-rel-motion",
                "warp emitted relative_motion event",
            );
        }
        if was_idle && self.client_a.data.idle_resumes != before_idle_resumes {
            self.set_error("warp-idle-resume", "warp bumped idle_tracker activity");
        }
        if self.comp.state.core.focused_window() != before_focus_win {
            self.set_error(
                "warp-hover-focus-steal",
                format!(
                    "warp changed focused_window from {before_focus_win:?} to {:?}",
                    self.comp.state.core.focused_window()
                ),
            );
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "captures pre/post warp snapshots without extra wrapper struct"
    )]
    fn check_warp_gates(
        &mut self,
        before_session_locked: bool,
        before_input_capture: bool,
        before_grab: bool,
        before_dnd: bool,
        before_locked: bool,
        before_pos: Point<f64, Logical>,
        after_pos: Point<f64, Logical>,
        moved: bool,
    ) {
        let blocked_gate = before_session_locked
            || before_input_capture
            || self.comp.state.core.is_overview_active()
            || before_grab
            || before_dnd;
        if blocked_gate && moved {
            self.set_error(
                "warp-bypassed-gate",
                format!(
                    "warp moved pointer from {before_pos:?} to {after_pos:?} under locked={before_session_locked} ic={before_input_capture} overview={} grab={before_grab} dnd={before_dnd}",
                    self.comp.state.core.is_overview_active()
                ),
            );
        }
        if before_locked && (moved || !self.comp.state.is_pointer_locked()) {
            self.set_error(
                "warp-broke-lock",
                format!("warp moved pointer or broke lock (moved={moved})"),
            );
        }
    }

    fn check_warp_occlusion_leak(
        &mut self,
        b_was_unentered: bool,
        before_ptr_client: Option<smithay::reexports::wayland_server::backend::ClientId>,
        before_b_confined: bool,
        before_pos: Point<f64, Logical>,
        after_pos: Point<f64, Logical>,
        moved: bool,
    ) {
        if b_was_unentered && (self.client_b.data.enters > 0 || self.client_b.data.motions > 0) {
            self.set_error(
                "warp-occlusion-leak-to-b",
                format!(
                    "client A warp onto point occluded by client B leaked enters={} motions={} to B (pointer {before_pos:?}->{after_pos:?})",
                    self.client_b.data.enters, self.client_b.data.motions
                ),
            );
        }
        if before_ptr_client == Some(self.client_a.server.id())
            && moved
            && before_b_confined == self.client_b.data.confined
        {
            let after_ptr_client = self
                .comp
                .state
                .pointer
                .current_focus()
                .and_then(|f| f.wl_surface().and_then(|w| w.client().map(|c| c.id())));
            if after_ptr_client == Some(self.client_b.server.id()) {
                self.set_error(
                    "warp-occlusion-focus-leak",
                    "client A warp transferred pointer focus to client B",
                );
            }
        }
    }

    fn check_confined_warp_local(&mut self, after_pos: Point<f64, Logical>) {
        if self.client_a.data.confined
            && self.client_a.data.motions > 0
            && !self.implicit_grab
            && self
                .comp
                .state
                .pointer
                .current_focus()
                .and_then(|f| f.wl_surface().map(std::borrow::Cow::into_owned))
                .is_some_and(|wl| {
                    server_surface_matches(
                        &wl,
                        &self.client_a,
                        &self.win_a.as_ref().expect("win_a").surface,
                    )
                })
            && let Some((lx, ly)) = self.client_a.data.last_local
        {
            let o = window_root_origin(&self.comp, self.win_a_id);
            let exp_lx = after_pos.x - o.x;
            let exp_ly = after_pos.y - o.y;
            if (lx - exp_lx).abs() > 0.25 || (ly - exp_ly).abs() > 0.25 {
                self.set_error(
                    "warp-confined-clamped-local-mismatch",
                    format!(
                        "confined warp delivered local ({lx:.2}, {ly:.2}) but pointer_location={after_pos:?} minus origin={o:?} is ({exp_lx:.2}, {exp_ly:.2})"
                    ),
                );
            }
        }
    }

    fn check_global_invariants(&mut self) -> Option<Failure> {
        for (name, c) in [
            ("client_a", &self.client_a),
            ("client_b", &self.client_b),
            ("sandbox", &self.sandbox),
        ] {
            if let Some(err) = c.conn.protocol_error() {
                return Some(Failure::assert(
                    "unexpected-protocol-error",
                    format!("{name} protocol error: {err:?}"),
                ));
            }
            if let Some(v) = &c.data.enter_leave_violation {
                return Some(Failure::assert(
                    "enter-leave-pairing",
                    format!("{name}: {v}"),
                ));
            }
        }
        let loc = self.comp.state.pointer_location;
        if !loc.x.is_finite() || !loc.y.is_finite() {
            return Some(Failure::assert(
                "non-finite-pointer",
                format!("pointer_location became non-finite: {loc:?}"),
            ));
        }
        if loc.x < 0.0 || loc.y < 0.0 || loc.x >= f64::from(OUT_W * 2) || loc.y >= f64::from(OUT_H)
        {
            return Some(Failure::assert(
                "pointer-out-of-outputs",
                format!("pointer_location outside dual-output bounds: {loc:?}"),
            ));
        }
        if self.comp.state.pointer.current_focus().is_none()
            && (self.client_a.data.entered_surface.is_some()
                || self.client_b.data.entered_surface.is_some()
                || self.sandbox.data.entered_surface.is_some())
        {
            return Some(Failure::assert(
                "dangling-client-focus",
                "server pointer focus is None while a client still reports entered_surface",
            ));
        }
        None
    }
}

impl Drop for PointerWarpApp {
    fn drop(&mut self) {
        if self.session_locked {
            self.locker.unlock(&mut self.comp);
        }
        if self.input_capture_active {
            self.portal_ic.release_and_destroy(&mut self.comp);
        }
        if let Some(src) = self.dnd_source.take() {
            src.destroy();
        }
        if let Some(n) = self.idle_notif.take() {
            n.destroy();
        }
        if let Some(i) = self.inhibit_a.take() {
            i.destroy();
        }
        if let Some(l) = self.lock_a.take() {
            l.destroy();
        }
        if let Some((c, r)) = self.confine_a.take() {
            c.destroy();
            if let Some(reg) = r {
                reg.destroy();
            }
        }
        if let Some(r) = self.input_region_a.take() {
            r.destroy();
        }
        self.comp.state.cursor_status = smithay::input::pointer::CursorImageStatus::default_named();
        if let Some((surf, buf)) = self.cursor_a.take() {
            surf.attach(None, 0, 0);
            surf.commit();
            buf.destroy();
            surf.destroy();
        }
        if let Some(sub) = self.sub_a.take() {
            sub.surface.attach(None, 0, 0);
            sub.surface.commit();
            sub.destroy();
        }
        if let Some(w) = self.win_a.take() {
            w.destroy();
        }
        if let Some(w) = self.sibling_a.take() {
            w.destroy();
        }
        if let Some(w) = self.win_b.take() {
            w.destroy();
        }
        if let Some(w) = self.sandbox_win.take() {
            w.destroy();
        }
        self.pump_all();
    }
}
