// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};

use kylver_compositor::state::ClientState;
use kylver_core::{Action, OutputId, Rect, Size, WindowId, rules::PlacementSource};
use kylver_protocol::ipc::OutputSummary;
use kylver_ssd::{SsdInsets, SsdNegotiationPolicy};
use kylver_tokens::{
    WindowRuleStore,
    hdr::MatchPattern,
    rules::{
        PlacementRuleSection, RuleMeta, RuleSourceLayer, WindowRule, WindowRuleConfig,
        WindowRuleMatch,
    },
};
use smithay::backend::input::{ButtonState, KeyState, Keycode, TouchSlot};
use smithay::utils::SERIAL_COUNTER;
use tear_host::Failure;
use wayland_client::protocol::wl_data_device_manager::DndAction;
use wayland_client::protocol::wl_data_source::WlDataSource;
use wayland_protocols::xdg::toplevel_drag::v1::client::xdg_toplevel_drag_v1::XdgToplevelDragV1;

use super::client::{
    DND_MIME, DragClient, LockerClient, ToplevelHandle, WlrClipboardClient, pump_clients,
};
use super::probes;
use super::{DragAction, DragOriginKind, MoveTarget, OffsetKind, ProbeKind, ToplevelDragSnap};
use kylver_tear_support::wire::IsolatedCompositor;

const OUT_W: i32 = 1280;
const OUT_H: i32 = 720;
const DRAG_ACTIVE_Z: i32 = 1000;
const BTN_LEFT: u32 = 0x110;
const EV_ESC: u32 = 1;
const TOUCH_SLOT: u32 = 1;

pub(crate) fn ssd_insets_for(comp: &IsolatedCompositor, id: WindowId) -> SsdInsets {
    kylver_compositor::ssd_input::floating_window_ssd_insets(
        &comp.state,
        id,
        SsdNegotiationPolicy::default(),
    )
}

pub(crate) fn make_tag_rule(id: &str, tag: &str, floating: bool, centered: bool) -> WindowRule {
    WindowRule {
        filename: format!("{id}.toml"),
        path: std::path::PathBuf::from(format!("{id}.toml")),
        layer: RuleSourceLayer::User,
        config: WindowRuleConfig {
            rule: RuleMeta {
                id: id.to_owned(),
                label: String::new(),
                enabled: true,
                priority: 10,
            },
            matcher: WindowRuleMatch {
                tag: Some(MatchPattern::Exact(tag.to_owned())),
                ..WindowRuleMatch::default()
            },
            placement: Some(PlacementRuleSection {
                floating: Some(floating),
                centered: Some(centered),
                workspace: None,
                output: None,
                initial_size: None,
            }),
            transparency: None,
            hdr: None,
        },
    }
}

fn rule_store() -> WindowRuleStore {
    WindowRuleStore::in_memory(vec![
        make_tag_rule("tear-drag-sticky-tiled", "sticky-tiled", false, false),
        make_tag_rule("tear-drag-sticky-centered", "sticky-centered", true, true),
    ])
}

#[derive(Clone, Debug)]
struct ExpectedRestore {
    output: OutputId,
    workspace: u32,
    floating: bool,
    floating_rect: Option<Rect>,
    maximized: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActiveInput {
    Pointer,
    Touch,
}

struct ActiveDrag {
    source: WlDataSource,
    drag: XdgToplevelDragV1,
    input: ActiveInput,
    attached_key: Option<u64>,
    attached_window: Option<WindowId>,
    offset: (i32, i32),
    last_pos: (f64, f64),
    restore: Option<ExpectedRestore>,
    pending_unmapped: bool,
    source_destroyed: bool,
}

struct ManagedWin {
    win_id: Option<WindowId>,
    handle: ToplevelHandle,
}

pub struct ToplevelDragApp {
    pub comp: IsolatedCompositor,
    out2: OutputId,
    client_a: DragClient,
    client_b: DragClient,
    sandbox: DragClient,
    locker: LockerClient,
    wlr_clip: Option<WlrClipboardClient>,
    origin_win: ToplevelHandle,
    origin_id: WindowId,
    target_win: ToplevelHandle,
    next_win_key: u64,
    extra_wins: BTreeMap<u64, ManagedWin>,
    active_drag: Option<ActiveDrag>,
    user_overrides: BTreeMap<WindowId, (u64, Rect)>,
    last_dropped: Option<(WindowId, u64)>,
    time_ms: u32,
    pub err: Option<Failure>,
}

impl ToplevelDragApp {
    pub fn open() -> Result<Self, Failure> {
        let mut comp =
            IsolatedCompositor::new("kylver-tear-toplevel-drag", Size::new(OUT_W, OUT_H), None)?;
        let _ = comp.state.add_output(OutputSummary {
            name: "DP-2".to_owned(),
            width: OUT_W as u32,
            height: OUT_H as u32,
            refresh_mhz: 60_000,
            scale_120: 120,
            x: OUT_W,
            y: 0,
            enabled: true,
            ..OutputSummary::default()
        });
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
        comp.state.set_rules_store(rule_store());

        let mut client_a = DragClient::connect(&mut comp, ClientState::default());
        let mut client_b = DragClient::connect(&mut comp, ClientState::default());
        let sandbox =
            DragClient::connect_sandboxed(&mut comp, &mut client_a, "org.tear.DragSandbox");
        let locker = LockerClient::connect(&mut comp);
        let wlr_clip = WlrClipboardClient::connect(&mut comp);

        let (origin_win, origin_id) = map_win(&mut comp, &mut client_a, (320, 220), (0, 0))?;
        let (target_win, target_id) = map_win(&mut comp, &mut client_b, (420, 320), (0, 0))?;
        comp.state.dispatch(Action::SetFloatingRect {
            id: origin_id,
            rect: Rect::new(40.0, 40.0, 320.0, 220.0),
        });
        comp.state.dispatch(Action::SetFloatingRect {
            id: target_id,
            rect: Rect::new(80.0, 120.0, 420.0, 320.0),
        });
        comp.state.dispatch(Action::FocusWindow { id: origin_id });
        comp.settle_animations();

        Ok(Self {
            comp,
            out2,
            client_a,
            client_b,
            sandbox,
            locker,
            wlr_clip,
            origin_win,
            origin_id,
            target_win,
            next_win_key: 1,
            extra_wins: BTreeMap::new(),
            active_drag: None,
            user_overrides: BTreeMap::new(),
            last_dropped: None,
            time_ms: 100,
            err: None,
        })
    }

    pub fn step(&mut self, action: DragAction) {
        self.err = None;
        self.time_ms = self.time_ms.wrapping_add(16);
        self.dispatch_action(action);
        self.pump_all();
        if self.err.is_none() {
            self.err = self.check_invariants();
        }
    }

    pub fn snapshot(&self) -> ToplevelDragSnap {
        ToplevelDragSnap {
            dnd_active: self.comp.state.dnd_active,
            has_active_drag: self.comp.state.toplevel_drag.has_active_drag(),
            active_dragged_window: self
                .comp
                .state
                .toplevel_drag
                .active_dragged_window_id()
                .map(|w| w.0),
            pointer_grabbed: self.comp.state.pointer.is_grabbed(),
            touch_grabbed: self.comp.state.touch.is_grabbed(),
            overview_active: self.comp.state.core.is_overview_active(),
            locked: self.comp.state.core.is_locked(),
            user_override_count: self.user_overrides.len(),
            window_count: self.comp.state.windows.len(),
        }
    }

    fn pump_all(&mut self) {
        pump_clients(
            &mut self.comp,
            &mut [&mut self.client_a, &mut self.client_b, &mut self.sandbox],
        );
        self.locker.pump(&mut self.comp);
    }

    fn set_error(&mut self, label: &'static str, msg: impl Into<String>) {
        if self.err.is_none() {
            self.err = Some(Failure::assert(label, msg.into()));
        }
    }

    fn is_interactive(&self) -> bool {
        !self.comp.state.core.is_locked() && !self.comp.state.core.is_overview_active()
    }

    fn ensure_focus_on_origin(&mut self) {
        self.comp
            .state
            .dispatch(Action::FocusWindow { id: self.origin_id });
        self.comp.settle_animations();
    }

    fn dispatch_action(&mut self, action: DragAction) {
        match action {
            DragAction::StartPreAttachedMapped {
                origin,
                offset,
                csd_geom,
                with_popup,
            } => self.start_pre_attached_mapped(origin, offset, csd_geom, with_popup),
            DragAction::StartPreAttachedUnmapped { offset, csd_geom } => {
                self.start_pre_attached_unmapped(offset, csd_geom);
            }
            DragAction::StartEmptyThenTearOff { offset, csd_geom } => {
                self.start_empty_then_tear_off(offset, csd_geom);
            }
            DragAction::StartTouchDrag { origin, offset } => {
                self.start_touch_drag(origin, offset);
            }
            DragAction::MapPendingTearOff { resize } => self.map_pending_tear_off(resize),
            DragAction::ResizeAttachedWindow => self.resize_attached_window(),
            DragAction::MoveActiveDrag { target } => self.move_active_drag(target),
            DragAction::AttachNewSurfaceMidDrag { offset } => {
                self.attach_new_surface_mid_drag(offset);
            }
            DragAction::UnmapAttachedSurface => self.unmap_attached_surface(),
            DragAction::DestroyAttachedToplevel => self.destroy_attached_toplevel(),
            DragAction::ReleaseDrop {
                target_accepts,
                target_absorbs,
            } => self.release_drop(target_accepts, target_absorbs),
            DragAction::CancelViaApi => self.cancel_via_api(),
            DragAction::CancelViaEscape => self.cancel_via_escape(),
            DragAction::TouchCancelActive => self.touch_cancel_active(),
            DragAction::ToggleOverview => self.toggle_overview(),
            DragAction::ExtLock => self.ext_lock(),
            DragAction::ExtUnlock => self.ext_unlock(),
            DragAction::SessionPauseReset => self.session_pause_reset(),
            DragAction::ApplyTagRuleToLastDropped { centered } => {
                self.apply_tag_rule_to_last_dropped(centered);
            }
            DragAction::DestroyDataSourceMidDrag => self.destroy_data_source_mid_drag(),
            DragAction::SetClipboardViaWlrDuringDrag => self.set_clipboard_via_wlr_during_drag(),
            DragAction::SandboxedDragRoundtrip => self.sandboxed_drag_roundtrip(),
            DragAction::RunProbe { kind } => self.run_probe(kind),
        }
    }

    fn alloc_extra_mapped(
        &mut self,
        origin: DragOriginKind,
        csd_geom: bool,
        with_popup: bool,
    ) -> Option<(u64, WindowId)> {
        self.trim_extra_windows();
        let geom = if csd_geom { (14, 10) } else { (0, 0) };
        let (mut handle, win_id) =
            map_win(&mut self.comp, &mut self.client_a, (280, 190), geom).ok()?;
        match origin {
            DragOriginKind::Tiled => {
                if self
                    .comp
                    .state
                    .core
                    .window(win_id)
                    .is_some_and(|w| w.floating)
                {
                    self.comp
                        .state
                        .dispatch(Action::ToggleFloating { id: win_id });
                }
            }
            DragOriginKind::Floating => {
                self.comp.state.dispatch(Action::SetFloatingRect {
                    id: win_id,
                    rect: Rect::new(360.0, 140.0, 280.0, 190.0),
                });
            }
            DragOriginKind::Maximized => {
                self.comp.state.dispatch(Action::SetMaximized {
                    id: win_id,
                    maximized: true,
                });
            }
        }
        if with_popup {
            self.client_a
                .attach_popup(&mut self.comp, &mut handle, (0, 0, 100, 30), (140, 110));
        }
        self.comp.settle_animations();
        let key = self.next_win_key;
        self.next_win_key += 1;
        self.extra_wins.insert(
            key,
            ManagedWin {
                win_id: Some(win_id),
                handle,
            },
        );
        Some((key, win_id))
    }

    fn alloc_extra_unmapped(&mut self) -> u64 {
        self.trim_extra_windows();
        let handle = self.client_a.create_unmapped_toplevel(&mut self.comp);
        let key = self.next_win_key;
        self.next_win_key += 1;
        self.extra_wins.insert(
            key,
            ManagedWin {
                win_id: None,
                handle,
            },
        );
        key
    }

    fn trim_extra_windows(&mut self) {
        let protected = self.active_drag.as_ref().and_then(|d| d.attached_key);
        let keys: Vec<u64> = self
            .extra_wins
            .keys()
            .copied()
            .filter(|k| Some(*k) != protected)
            .collect();
        if keys.len() >= 4 {
            for k in keys.into_iter().take(2) {
                if let Some(entry) = self.extra_wins.remove(&k) {
                    if let Some(id) = entry.win_id {
                        self.user_overrides.remove(&id);
                        if self.last_dropped.is_some_and(|(lid, _)| lid == id) {
                            self.last_dropped = None;
                        }
                    }
                    entry.handle.destroy_all();
                }
            }
            self.client_a.pump(&mut self.comp);
        }
    }

    fn snapshot_restore(&self, id: WindowId) -> Option<ExpectedRestore> {
        let w = self.comp.state.core.window(id)?;
        Some(ExpectedRestore {
            output: w.output,
            workspace: w.workspace,
            floating: w.floating,
            floating_rect: w.floating_rect,
            maximized: w.maximized,
        })
    }

    fn begin_pointer_press_on_origin(&mut self) -> Option<u32> {
        self.ensure_focus_on_origin();
        let rect = self
            .comp
            .state
            .core
            .window(self.origin_id)?
            .desired_pose
            .rect;
        self.client_a.data.last_press_serial = None;
        self.time_ms = self.time_ms.wrapping_add(1);
        self.comp.state.apply_pointer_motion(
            (f64::from(rect.x + 60.0), f64::from(rect.y + 60.0)).into(),
            self.time_ms,
        );
        self.time_ms = self.time_ms.wrapping_add(1);
        self.comp
            .state
            .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, self.time_ms);
        self.pump_all();
        self.client_a.data.last_press_serial
    }

    fn finish_and_destroy_drag_objs(&mut self, active: ActiveDrag) {
        if !active.source_destroyed {
            active.source.destroy();
        }
        active.drag.destroy();
        self.client_a.pump(&mut self.comp);
    }

    fn start_pre_attached_mapped(
        &mut self,
        origin: DragOriginKind,
        offset: OffsetKind,
        csd_geom: bool,
        with_popup: bool,
    ) {
        if self.active_drag.is_some() || !self.is_interactive() {
            return;
        }
        let Some((key, win_id)) = self.alloc_extra_mapped(origin, csd_geom, with_popup) else {
            return;
        };
        let restore = self.snapshot_restore(win_id);
        let before_rect = self
            .comp
            .state
            .core
            .window(win_id)
            .expect("win")
            .desired_pose
            .rect;
        let Some(serial) = self.begin_pointer_press_on_origin() else {
            self.comp
                .state
                .apply_pointer_button(BTN_LEFT, ButtonState::Released, self.time_ms + 1);
            return;
        };
        let (ox, oy) = offset.coords();
        let (source, drag) = self.client_a.create_source_and_drag();
        let toplevel = self.extra_wins[&key].handle.toplevel.clone();
        drag.attach(&toplevel, ox, oy);
        self.client_a.pump(&mut self.comp);

        let after_attach_rect = self
            .comp
            .state
            .core
            .window(win_id)
            .expect("win")
            .desired_pose
            .rect;
        if after_attach_rect != before_rect {
            self.set_error(
                "attach-before-start-no-move",
                "attaching mapped toplevel before start_drag moved it prematurely",
            );
            drag.destroy();
            source.destroy();
            self.comp
                .state
                .apply_pointer_button(BTN_LEFT, ButtonState::Released, self.time_ms + 1);
            return;
        }

        self.client_a
            .data
            .data_device
            .as_ref()
            .expect("dd")
            .start_drag(Some(&source), &self.origin_win.surface, None, serial);
        self.pump_all();
        if !self.comp.state.dnd_active {
            drag.destroy();
            source.destroy();
            self.comp
                .state
                .apply_pointer_button(BTN_LEFT, ButtonState::Released, self.time_ms + 1);
            return;
        }
        self.user_overrides.remove(&win_id);
        self.active_drag = Some(ActiveDrag {
            source,
            drag,
            input: ActiveInput::Pointer,
            attached_key: Some(key),
            attached_window: Some(win_id),
            offset: (ox, oy),
            last_pos: (
                self.comp.state.pointer_location.x,
                self.comp.state.pointer_location.y,
            ),
            restore,
            pending_unmapped: false,
            source_destroyed: false,
        });
    }

    fn start_pre_attached_unmapped(&mut self, offset: OffsetKind, _csd_geom: bool) {
        if self.active_drag.is_some() || !self.is_interactive() {
            return;
        }
        let key = self.alloc_extra_unmapped();
        let Some(serial) = self.begin_pointer_press_on_origin() else {
            self.comp
                .state
                .apply_pointer_button(BTN_LEFT, ButtonState::Released, self.time_ms + 1);
            return;
        };
        let (ox, oy) = offset.coords();
        let (source, drag) = self.client_a.create_source_and_drag();
        let toplevel = self.extra_wins[&key].handle.toplevel.clone();
        drag.attach(&toplevel, ox, oy);
        self.client_a
            .data
            .data_device
            .as_ref()
            .expect("dd")
            .start_drag(Some(&source), &self.origin_win.surface, None, serial);
        self.pump_all();
        if !self.comp.state.dnd_active {
            drag.destroy();
            source.destroy();
            self.comp
                .state
                .apply_pointer_button(BTN_LEFT, ButtonState::Released, self.time_ms + 1);
            return;
        }
        self.active_drag = Some(ActiveDrag {
            source,
            drag,
            input: ActiveInput::Pointer,
            attached_key: Some(key),
            attached_window: None,
            offset: (ox, oy),
            last_pos: (
                self.comp.state.pointer_location.x,
                self.comp.state.pointer_location.y,
            ),
            restore: None,
            pending_unmapped: true,
            source_destroyed: false,
        });
    }

    fn start_empty_then_tear_off(&mut self, offset: OffsetKind, _csd_geom: bool) {
        if self.active_drag.is_some() || !self.is_interactive() {
            return;
        }
        let Some(serial) = self.begin_pointer_press_on_origin() else {
            self.comp
                .state
                .apply_pointer_button(BTN_LEFT, ButtonState::Released, self.time_ms + 1);
            return;
        };
        let (source, drag) = self.client_a.create_source_and_drag();
        self.client_a
            .data
            .data_device
            .as_ref()
            .expect("dd")
            .start_drag(Some(&source), &self.origin_win.surface, None, serial);
        self.pump_all();
        if !self.comp.state.dnd_active {
            drag.destroy();
            source.destroy();
            self.comp
                .state
                .apply_pointer_button(BTN_LEFT, ButtonState::Released, self.time_ms + 1);
            return;
        }
        let key = self.alloc_extra_unmapped();
        let (ox, oy) = offset.coords();
        let toplevel = self.extra_wins[&key].handle.toplevel.clone();
        drag.attach(&toplevel, ox, oy);
        self.pump_all();
        self.active_drag = Some(ActiveDrag {
            source,
            drag,
            input: ActiveInput::Pointer,
            attached_key: Some(key),
            attached_window: None,
            offset: (ox, oy),
            last_pos: (
                self.comp.state.pointer_location.x,
                self.comp.state.pointer_location.y,
            ),
            restore: None,
            pending_unmapped: true,
            source_destroyed: false,
        });
    }

    fn start_touch_drag(&mut self, origin: DragOriginKind, offset: OffsetKind) {
        if self.active_drag.is_some() || !self.is_interactive() {
            return;
        }
        let Some((key, win_id)) = self.alloc_extra_mapped(origin, true, false) else {
            return;
        };
        let restore = self.snapshot_restore(win_id);
        self.ensure_focus_on_origin();
        let Some(origin_rect) = self
            .comp
            .state
            .core
            .window(self.origin_id)
            .map(|w| w.desired_pose.rect)
        else {
            return;
        };
        let slot = TouchSlot::from(Some(TOUCH_SLOT));
        self.client_a.data.last_touch_down_serial = None;
        self.time_ms = self.time_ms.wrapping_add(1);
        let touch_pos = (
            f64::from(origin_rect.x + 70.0),
            f64::from(origin_rect.y + 70.0),
        );
        self.comp
            .state
            .handle_touch_down(slot, touch_pos.into(), self.time_ms);
        self.comp.state.handle_touch_frame();
        self.pump_all();
        let Some(serial) = self.client_a.data.last_touch_down_serial else {
            self.comp.state.handle_touch_up(slot, self.time_ms + 1);
            self.comp.state.handle_touch_frame();
            return;
        };
        let (ox, oy) = offset.coords();
        let (source, drag) = self.client_a.create_source_and_drag();
        let toplevel = self.extra_wins[&key].handle.toplevel.clone();
        drag.attach(&toplevel, ox, oy);
        self.client_a
            .data
            .data_device
            .as_ref()
            .expect("dd")
            .start_drag(Some(&source), &self.origin_win.surface, None, serial);
        self.pump_all();
        if !self.comp.state.dnd_active {
            drag.destroy();
            source.destroy();
            self.comp.state.handle_touch_up(slot, self.time_ms + 1);
            self.comp.state.handle_touch_frame();
            return;
        }
        self.user_overrides.remove(&win_id);
        self.active_drag = Some(ActiveDrag {
            source,
            drag,
            input: ActiveInput::Touch,
            attached_key: Some(key),
            attached_window: Some(win_id),
            offset: (ox, oy),
            last_pos: touch_pos,
            restore,
            pending_unmapped: false,
            source_destroyed: false,
        });
    }

    fn map_pending_tear_off(&mut self, resize: bool) {
        let Some(key) = self
            .active_drag
            .as_ref()
            .filter(|d| d.pending_unmapped && !d.source_destroyed)
            .and_then(|d| d.attached_key)
        else {
            return;
        };
        let Some(shm) = self.client_a.data.shm.clone() else {
            return;
        };
        let before: BTreeSet<WindowId> = self.comp.state.windows.keys().copied().collect();
        let qh = self.client_a.handle();
        let Some(entry) = self.extra_wins.get_mut(&key) else {
            return;
        };
        entry.handle.attach_and_commit_buffer(
            &shm,
            &qh,
            &mut self.client_a.data,
            (260, 180),
            (12, 8),
        );
        self.pump_all();
        let Some(win_id) = self
            .comp
            .state
            .windows
            .keys()
            .copied()
            .find(|id| !before.contains(id))
        else {
            return;
        };
        if let Some(entry) = self.extra_wins.get_mut(&key) {
            entry.win_id = Some(win_id);
            if resize {
                entry.handle.attach_and_commit_buffer(
                    &shm,
                    &qh,
                    &mut self.client_a.data,
                    (340, 230),
                    (12, 8),
                );
            }
        }
        self.pump_all();
        if let Some(d) = self.active_drag.as_mut() {
            d.attached_window = Some(win_id);
            d.pending_unmapped = false;
        }
    }

    fn resize_attached_window(&mut self) {
        let Some(key) = self
            .active_drag
            .as_ref()
            .filter(|d| !d.pending_unmapped && !d.source_destroyed)
            .and_then(|d| d.attached_key)
        else {
            return;
        };
        let Some(shm) = self.client_a.data.shm.clone() else {
            return;
        };
        let qh = self.client_a.handle();
        let Some(entry) = self.extra_wins.get_mut(&key) else {
            return;
        };
        if !entry.handle.alive || !entry.handle.mapped {
            return;
        }
        let next_size = entry.handle.shm.as_ref().map_or((300, 210), |b| {
            (if b.size.0 == 300 { 220 } else { 300 }, 200)
        });
        entry.handle.attach_and_commit_buffer(
            &shm,
            &qh,
            &mut self.client_a.data,
            next_size,
            entry.handle.geom_origin,
        );
        self.pump_all();
    }

    fn move_active_drag(&mut self, target: MoveTarget) {
        let Some(input) = self.active_drag.as_ref().map(|d| d.input) else {
            return;
        };
        let pos = target.coords();
        self.time_ms = self.time_ms.wrapping_add(4);
        match input {
            ActiveInput::Pointer => {
                self.comp
                    .state
                    .apply_pointer_motion(pos.into(), self.time_ms);
            }
            ActiveInput::Touch => {
                let slot = TouchSlot::from(Some(TOUCH_SLOT));
                self.comp
                    .state
                    .handle_touch_motion(slot, pos.into(), self.time_ms);
                self.comp.state.handle_touch_frame();
            }
        }
        if let Some(d) = self.active_drag.as_mut() {
            d.last_pos = pos;
        }
        self.pump_all();
        if let Some(d) = self.active_drag.as_ref()
            && !d.source_destroyed
            && let Some(win_id) = d.attached_window
            && self.comp.state.toplevel_drag.is_dragged_window(win_id)
        {
            if matches!(target, MoveTarget::SeamStraddle)
                && let Some(key) = d.attached_key
                && let Some(entry) = self.extra_wins.get(&key)
                && entry.handle.mapped
                && let Some(r) = self
                    .comp
                    .state
                    .core
                    .window(win_id)
                    .map(|w| w.desired_pose.rect)
                && r.x < OUT_W as f32
                && r.x + r.width > OUT_W as f32
            {
                let count = self
                    .client_a
                    .data
                    .entered_output_count(&entry.handle.surface);
                if count != 2 {
                    self.set_error(
                        "seam-straddle-two-outputs",
                        format!("expected 2 entered outputs on seam straddle ({r:?}), got {count}"),
                    );
                }
            }
            if matches!(target, MoveTarget::Output2Center)
                && let Some(win) = self.comp.state.core.window(win_id)
                && win.output != self.out2
            {
                self.set_error(
                    "move-to-out2-membership",
                    format!(
                        "expected dragged window on out2 ({:?}), got {:?}",
                        self.out2, win.output
                    ),
                );
            }
        }
    }

    fn attach_new_surface_mid_drag(&mut self, offset: OffsetKind) {
        let Some(d) = self.active_drag.as_ref() else {
            return;
        };
        if d.attached_key.is_some() || d.source_destroyed {
            return;
        }
        let key = self.alloc_extra_unmapped();
        let (ox, oy) = offset.coords();
        let toplevel = self.extra_wins[&key].handle.toplevel.clone();
        if let Some(d) = self.active_drag.as_mut() {
            d.drag.attach(&toplevel, ox, oy);
            d.attached_key = Some(key);
            d.attached_window = None;
            d.offset = (ox, oy);
            d.restore = None;
            d.pending_unmapped = true;
        }
        self.pump_all();
    }

    fn unmap_attached_surface(&mut self) {
        let Some(key) = self
            .active_drag
            .as_ref()
            .filter(|d| !d.pending_unmapped)
            .and_then(|d| d.attached_key)
        else {
            return;
        };
        if let Some(entry) = self.extra_wins.get_mut(&key) {
            entry.handle.unmap();
            entry.win_id = None;
        }
        self.pump_all();
        if let Some(d) = self.active_drag.as_mut() {
            d.attached_key = None;
            d.attached_window = None;
            d.restore = None;
            d.pending_unmapped = false;
        }
    }

    fn destroy_attached_toplevel(&mut self) {
        let Some(key) = self.active_drag.as_ref().and_then(|d| d.attached_key) else {
            return;
        };
        if let Some(entry) = self.extra_wins.remove(&key) {
            if let Some(id) = entry.win_id {
                self.user_overrides.remove(&id);
            }
            entry.handle.destroy_all();
        }
        self.pump_all();
        if let Some(d) = self.active_drag.as_mut() {
            d.attached_key = None;
            d.attached_window = None;
            d.restore = None;
            d.pending_unmapped = false;
        }
    }

    fn release_drop(&mut self, target_accepts: bool, target_absorbs: bool) {
        let Some(active) = self.active_drag.take() else {
            return;
        };
        if target_accepts {
            self.client_b.data.auto_accept_mime = Some(DND_MIME.to_owned());
            self.client_b.data.auto_accept_action = Some(DndAction::Move);
        } else {
            self.client_b.data.auto_accept_mime = None;
            self.client_b.data.auto_accept_action = None;
        }
        self.client_b.data.reset_dnd_counters();
        if target_accepts {
            let pos = MoveTarget::OverDropTarget.coords();
            self.time_ms = self.time_ms.wrapping_add(2);
            match active.input {
                ActiveInput::Pointer => {
                    self.comp
                        .state
                        .apply_pointer_motion(pos.into(), self.time_ms);
                }
                ActiveInput::Touch => {
                    let slot = TouchSlot::from(Some(TOUCH_SLOT));
                    self.comp
                        .state
                        .handle_touch_motion(slot, pos.into(), self.time_ms);
                    self.comp.state.handle_touch_frame();
                }
            }
            self.pump_all();
        }

        self.time_ms = self.time_ms.wrapping_add(2);
        match active.input {
            ActiveInput::Pointer => {
                self.comp
                    .state
                    .apply_pointer_button(BTN_LEFT, ButtonState::Released, self.time_ms);
            }
            ActiveInput::Touch => {
                let slot = TouchSlot::from(Some(TOUCH_SLOT));
                self.comp.state.handle_touch_up(slot, self.time_ms);
                self.comp.state.handle_touch_frame();
            }
        }
        self.pump_all();

        let absorbed = target_accepts && target_absorbs && self.client_b.data.drop_count > 0;
        if absorbed {
            if let Some(key) = active.attached_key
                && let Some(entry) = self.extra_wins.remove(&key)
            {
                if let Some(id) = entry.win_id {
                    self.user_overrides.remove(&id);
                }
                entry.handle.destroy_all();
            }
            self.client_b.data.finish_and_clear_offers();
        } else {
            self.client_b.data.destroy_old_offers();
            if !active.source_destroyed
                && let (Some(win_id), Some(key)) = (active.attached_window, active.attached_key)
                && let Some(win) = self.comp.state.core.window(win_id)
            {
                let landed_rect = win.desired_pose.rect;
                let source = self.comp.state.window_placement_source(win_id);
                if source != PlacementSource::UserOverride {
                    self.set_error(
                        "drop-marks-user-override",
                        format!("expected UserOverride after drop, got {source:?}"),
                    );
                } else {
                    self.user_overrides.insert(win_id, (key, landed_rect));
                    self.last_dropped = Some((win_id, key));
                }
            }
        }
        self.finish_and_destroy_drag_objs(active);
    }

    fn verify_restore(&mut self, win_id: WindowId, restore: ExpectedRestore, label: &'static str) {
        let Some(win) = self.comp.state.core.window(win_id) else {
            return;
        };
        if win.output != restore.output
            || win.workspace != restore.workspace
            || win.floating != restore.floating
            || win.maximized != restore.maximized
        {
            self.set_error(
                label,
                format!(
                    "cancel restore mismatch: expected out={:?} ws={} float={} max={}, got out={:?} ws={} float={} max={}",
                    restore.output,
                    restore.workspace,
                    restore.floating,
                    restore.maximized,
                    win.output,
                    win.workspace,
                    win.floating,
                    win.maximized,
                ),
            );
            return;
        }
        let cur_rect = if self.comp.state.core.is_overview_active() {
            win.floating_rect.unwrap_or(win.desired_pose.rect)
        } else {
            win.desired_pose.rect
        };
        if restore.floating
            && let Some(exp) = restore.floating_rect
            && (cur_rect.x - exp.x).abs() > 1.0
        {
            self.set_error(
                label,
                format!("cancel floating rect mismatch: expected {exp:?}, got {cur_rect:?}"),
            );
        }
    }

    fn release_active_input(&mut self, input: ActiveInput) {
        match input {
            ActiveInput::Pointer => {
                self.comp.state.apply_pointer_button(
                    BTN_LEFT,
                    ButtonState::Released,
                    self.time_ms + 1,
                );
            }
            ActiveInput::Touch => {
                let slot = TouchSlot::from(Some(TOUCH_SLOT));
                self.comp.state.handle_touch_up(slot, self.time_ms + 1);
                self.comp.state.handle_touch_frame();
            }
        }
    }

    fn cancel_via_api(&mut self) {
        let Some(active) = self.active_drag.take() else {
            return;
        };
        self.comp
            .state
            .cancel_dnd(SERIAL_COUNTER.next_serial(), self.time_ms);
        self.release_active_input(active.input);
        self.pump_all();
        if !active.source_destroyed
            && let (Some(win_id), Some(restore)) = (active.attached_window, active.restore.clone())
        {
            self.verify_restore(win_id, restore, "cancel-api-restore");
        }
        self.finish_and_destroy_drag_objs(active);
    }

    fn cancel_via_escape(&mut self) {
        let Some(active) = self.active_drag.take() else {
            return;
        };
        self.comp
            .state
            .handle_key_event(Keycode::new(EV_ESC + 8), KeyState::Pressed, self.time_ms);
        self.comp.state.handle_key_event(
            Keycode::new(EV_ESC + 8),
            KeyState::Released,
            self.time_ms + 1,
        );
        self.release_active_input(active.input);
        self.pump_all();
        if !active.source_destroyed
            && let (Some(win_id), Some(restore)) = (active.attached_window, active.restore.clone())
        {
            self.verify_restore(win_id, restore, "cancel-escape-restore");
        }
        self.finish_and_destroy_drag_objs(active);
    }

    fn touch_cancel_active(&mut self) {
        let Some(active) = self.active_drag.take() else {
            return;
        };
        if active.input != ActiveInput::Touch {
            self.active_drag = Some(active);
            return;
        }
        let slot = TouchSlot::from(Some(TOUCH_SLOT));
        self.comp.state.handle_touch_cancel(slot);
        self.pump_all();
        if !active.source_destroyed
            && let (Some(win_id), Some(restore)) = (active.attached_window, active.restore.clone())
        {
            self.verify_restore(win_id, restore, "touch-cancel-restore");
        }
        self.finish_and_destroy_drag_objs(active);
    }

    fn toggle_overview(&mut self) {
        if self.comp.state.core.is_locked() {
            return;
        }
        if self.comp.state.core.is_overview_active() {
            self.comp.state.dispatch(Action::CloseOverview {
                mode: kylver_core::CloseOverviewMode::Cancel,
            });
            self.pump_all();
            return;
        }
        let cancelled_drag = self.active_drag.take();
        self.comp.state.dispatch(Action::OpenOverview);
        if let Some(active) = cancelled_drag {
            self.release_active_input(active.input);
            self.pump_all();
            if !active.source_destroyed
                && let (Some(win_id), Some(restore)) =
                    (active.attached_window, active.restore.clone())
            {
                self.verify_restore(win_id, restore, "overview-cancel-restore");
            }
            self.finish_and_destroy_drag_objs(active);
        }
    }

    fn ext_lock(&mut self) {
        if self.comp.state.core.is_locked() {
            return;
        }
        let cancelled_drag = self.active_drag.take();
        let _ = self.locker.lock(&mut self.comp);
        if let Some(active) = cancelled_drag {
            self.release_active_input(active.input);
            self.pump_all();
            self.finish_and_destroy_drag_objs(active);
        }
    }

    fn ext_unlock(&mut self) {
        if !self.comp.state.core.is_locked() {
            return;
        }
        self.locker.unlock(&mut self.comp);
        self.pump_all();
    }

    fn session_pause_reset(&mut self) {
        let cancelled_drag = self.active_drag.take();
        self.comp.state.reset_input_state_for_session_pause();
        if let Some(active) = cancelled_drag {
            self.release_active_input(active.input);
            self.pump_all();
            self.finish_and_destroy_drag_objs(active);
        }
    }

    fn apply_tag_rule_to_last_dropped(&mut self, centered: bool) {
        let Some((win_id, key)) = self.last_dropped else {
            return;
        };
        let Some(entry) = self.extra_wins.get(&key) else {
            return;
        };
        if !entry.handle.alive || !entry.handle.mapped {
            return;
        }
        if self.active_drag.as_ref().and_then(|d| d.attached_window) == Some(win_id) {
            return;
        }
        let tag = if centered {
            "sticky-centered"
        } else {
            "sticky-tiled"
        };
        if let Some(tag_mgr) = self.client_a.data.tag_mgr.as_ref() {
            tag_mgr.set_toplevel_tag(&entry.handle.toplevel, tag.to_owned());
            self.pump_all();
        }
    }

    fn destroy_data_source_mid_drag(&mut self) {
        let Some(active) = self.active_drag.as_mut() else {
            return;
        };
        if active.source_destroyed {
            return;
        }
        active.source.destroy();
        active.source_destroyed = true;
        self.pump_all();
        if self.comp.state.toplevel_drag.has_active_drag() {
            self.set_error(
                "src-destroy-clears-toplevel-drag",
                "wl_data_source.destroy() left toplevel_drag.has_active_drag() == true",
            );
            return;
        }
        if self.comp.state.dnd_active || self.comp.state.pointer.is_grabbed() {
            self.set_error(
                "src-destroy-ends-dnd-grab",
                format!(
                    "wl_data_source.destroy() left dnd_active={} pointer_grabbed={}",
                    self.comp.state.dnd_active,
                    self.comp.state.pointer.is_grabbed()
                ),
            );
            return;
        }
        if let Some(finished) = self.active_drag.take() {
            self.release_active_input(finished.input);
            self.finish_and_destroy_drag_objs(finished);
        }
    }

    fn set_clipboard_via_wlr_during_drag(&mut self) {
        if self.active_drag.is_none() {
            return;
        }
        if let Some(ref mut wlr) = self.wlr_clip {
            wlr.set_clipboard_text(&mut self.comp, "text/plain");
            self.pump_all();
        }
    }

    fn sandboxed_drag_roundtrip(&mut self) {
        if self.active_drag.is_some() || !self.is_interactive() {
            return;
        }
        if self.sandbox.data.drag_mgr_version != Some(1) {
            self.set_error(
                "sandbox-global-missing",
                "sandboxed client lost xdg_toplevel_drag_manager_v1 v1",
            );
            return;
        }
        let Ok((origin, origin_id)) =
            map_win(&mut self.comp, &mut self.sandbox, (260, 180), (0, 0))
        else {
            return;
        };
        let Ok((tab, tab_id)) = map_win(&mut self.comp, &mut self.sandbox, (220, 160), (6, 4))
        else {
            origin.destroy_all();
            return;
        };
        self.comp
            .state
            .dispatch(Action::FocusWindow { id: origin_id });
        self.comp.settle_animations();
        let rect = self
            .comp
            .state
            .core
            .window(origin_id)
            .expect("sbx origin")
            .desired_pose
            .rect;
        self.sandbox.data.last_press_serial = None;
        self.comp.state.apply_pointer_motion(
            (f64::from(rect.x + 50.0), f64::from(rect.y + 50.0)).into(),
            self.time_ms,
        );
        self.comp
            .state
            .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, self.time_ms + 1);
        self.sandbox.pump(&mut self.comp);
        if let Some(serial) = self.sandbox.data.last_press_serial {
            let (src, drag) = self.sandbox.create_source_and_drag();
            drag.attach(&tab.toplevel, 20, 12);
            self.sandbox
                .data
                .data_device
                .as_ref()
                .expect("sbx dd")
                .start_drag(Some(&src), &origin.surface, None, serial);
            self.sandbox.pump(&mut self.comp);
            if self.comp.state.toplevel_drag.active_dragged_window_id() != Some(tab_id) {
                self.set_error(
                    "sandbox-drag-activate",
                    "sandboxed client failed to activate xdg_toplevel_drag_v1",
                );
            }
            self.comp
                .state
                .apply_pointer_motion((1480.0, 260.0).into(), self.time_ms + 2);
            self.sandbox.pump(&mut self.comp);
            self.comp
                .state
                .apply_pointer_button(BTN_LEFT, ButtonState::Released, self.time_ms + 3);
            self.sandbox.pump(&mut self.comp);
            drag.destroy();
            src.destroy();
        } else {
            self.comp
                .state
                .apply_pointer_button(BTN_LEFT, ButtonState::Released, self.time_ms + 2);
        }
        origin.destroy_all();
        tab.destroy_all();
        self.sandbox.pump(&mut self.comp);
    }

    fn run_probe(&mut self, kind: ProbeKind) {
        self.err = match kind {
            ProbeKind::GlobalAndManagerDestroy => probes::probe_global_and_manager_destroy(),
            ProbeKind::InvalidSourceAllFour => probes::probe_invalid_source_all_four(),
            ProbeKind::InvalidSourceAfterManagerDestroy => {
                probes::probe_invalid_source_after_manager_destroy()
            }
            ProbeKind::ToplevelAttachedAllCases => probes::probe_toplevel_attached_all_cases(),
            ProbeKind::OngoingDragAndPendingDestroy => {
                probes::probe_ongoing_drag_and_pending_destroy()
            }
            ProbeKind::SourceDestroyMidDrag => probes::probe_source_destroy_mid_drag(),
            ProbeKind::DisconnectSourceFirstAndDragFirst => {
                probes::probe_disconnect_source_first_and_drag_first()
            }
            ProbeKind::PopupSeamAndHitExclusion => probes::probe_popup_seam_and_hit_exclusion(),
            ProbeKind::PortalInputCaptureExclusion => {
                probes::probe_portal_input_capture_exclusion()
            }
            ProbeKind::DataControlCoexistence => probes::probe_data_control_coexistence(),
            ProbeKind::TouchCancelDuringDrag => probes::probe_touch_cancel_during_drag(),
            ProbeKind::MaximizedAndTagRuleRestore => probes::probe_maximized_and_tag_rule_restore(),
            ProbeKind::OverlappingStartDrag => probes::probe_overlapping_start_drag(),
            ProbeKind::TouchDragCancelOverAcceptingTarget => {
                probes::probe_touch_drag_cancel_over_accepting_target()
            }
            ProbeKind::TouchOriginDestroyMidDrag => probes::probe_touch_origin_destroy_mid_drag(),
            ProbeKind::StashedAndFullscreenGuarded => {
                probes::probe_stashed_and_fullscreen_guarded()
            }
            ProbeKind::CrossOutputFocusValid => probes::probe_cross_output_focus_valid(),
            ProbeKind::MaximizedFloatingPreRectRestore => {
                probes::probe_maximized_floating_pre_rect_restore()
            }
            ProbeKind::HotkeyMidDragExcludesDraggedWindow => {
                probes::probe_hotkey_mid_drag_excludes_dragged_window()
            }
        };
    }

    fn check_invariants(&self) -> Option<Failure> {
        if let Some(e) = self.client_a.protocol_error() {
            return Some(Failure::assert("client-a-protocol-error", e));
        }
        if let Some(e) = self.client_b.protocol_error() {
            return Some(Failure::assert("client-b-protocol-error", e));
        }
        if let Some(e) = self.sandbox.protocol_error() {
            return Some(Failure::assert("sandbox-protocol-error", e));
        }
        if let Some(e) = self.locker.protocol_error() {
            return Some(Failure::assert("locker-protocol-error", e));
        }
        if self.comp.state.toplevel_drag.has_pending_finalize() {
            return Some(Failure::assert(
                "no-dangling-pending-finalize",
                "toplevel_drag.has_pending_finalize() leaked across step",
            ));
        }
        if self.is_interactive()
            && let Some(fid) = self.comp.state.core.focused_window()
            && let Some(fw) = self.comp.state.core.window(fid)
            && fw.output != self.comp.state.core.focused_output()
        {
            return Some(Failure::assert(
                "focused-window-matches-focused-output",
                format!(
                    "focused_window {fid:?} is on {:?}, but focused_output is {:?}",
                    fw.output,
                    self.comp.state.core.focused_output()
                ),
            ));
        }
        let active_win = self.comp.state.toplevel_drag.active_dragged_window_id();
        if self.active_drag.is_none() {
            if self.comp.state.dnd_active
                || self.comp.state.toplevel_drag.has_active_drag()
                || (self.comp.state.pointer.is_grabbed()
                    && !self.comp.state.core.is_locked()
                    && self.comp.state.core.active_grab().is_none())
                || (self.comp.state.touch.is_grabbed() && !self.comp.state.core.is_locked())
            {
                return Some(Failure::assert(
                    "no-stuck-grabs-when-idle",
                    format!(
                        "stuck state: dnd_active={} active_drag={} ptr_grab={} touch_grab={}",
                        self.comp.state.dnd_active,
                        self.comp.state.toplevel_drag.has_active_drag(),
                        self.comp.state.pointer.is_grabbed(),
                        self.comp.state.touch.is_grabbed(),
                    ),
                ));
            }
        } else if let Some(win_id) = active_win
            && let Some(win) = self.comp.state.core.window(win_id)
            && !win.stashed
            && !win.fullscreen
        {
            if !win.floating || win.maximized || win.desired_pose.z_index != DRAG_ACTIVE_Z {
                return Some(Failure::assert(
                    "active-dragged-pose-invariant",
                    format!(
                        "dragged window {win_id:?}: floating={} max={} z={}",
                        win.floating, win.maximized, win.desired_pose.z_index
                    ),
                ));
            }
            if let Some(d) = self.active_drag.as_ref()
                && !d.source_destroyed
            {
                let pos = match d.input {
                    ActiveInput::Pointer => (
                        self.comp.state.pointer_location.x,
                        self.comp.state.pointer_location.y,
                    ),
                    ActiveInput::Touch => d.last_pos,
                };
                let insets = ssd_insets_for(&self.comp, win_id);
                let exp_x = pos.0 as f32 - d.offset.0 as f32 - insets.left;
                let exp_y = pos.1 as f32 - d.offset.1 as f32 - insets.top;
                let r = win.desired_pose.rect;
                if !r.x.is_finite()
                    || !r.y.is_finite()
                    || (r.x - exp_x).abs() > 1.0
                    || (r.y - exp_y).abs() > 1.0
                {
                    return Some(Failure::assert(
                        "drag-offset-math",
                        format!("expected ({exp_x}, {exp_y}), got ({}, {})", r.x, r.y),
                    ));
                }
            }
        }
        if self.comp.state.core.active_grab().is_none() {
            for &win_id in self.comp.state.core.window_order() {
                if Some(win_id) != active_win
                    && self
                        .comp
                        .state
                        .core
                        .window(win_id)
                        .is_some_and(|w| w.desired_pose.z_index == DRAG_ACTIVE_Z)
                {
                    return Some(Failure::assert(
                        "no-leaked-drag-z-index",
                        format!("non-dragged window {win_id:?} kept DRAG_ACTIVE_Z"),
                    ));
                }
            }
        }
        let overview_active = self.comp.state.core.is_overview_active();
        for (&win_id, &(_key, landed_rect)) in &self.user_overrides {
            if let Some(win) = self.comp.state.core.window(win_id)
                && Some(win_id) != active_win
            {
                let src = self.comp.state.window_placement_source(win_id);
                let cur_rect = if overview_active {
                    win.floating_rect.unwrap_or(win.desired_pose.rect)
                } else {
                    win.desired_pose.rect
                };
                if !win.floating
                    || src != PlacementSource::UserOverride
                    || (cur_rect.x - landed_rect.x).abs() > 1.0
                    || (cur_rect.y - landed_rect.y).abs() > 1.0
                {
                    return Some(Failure::assert(
                        "user-override-persisted",
                        format!(
                            "window {win_id:?} lost UserOverride: float={} src={src:?} rect={cur_rect:?} expected={landed_rect:?}",
                            win.floating
                        ),
                    ));
                }
            }
        }
        None
    }
}

impl Drop for ToplevelDragApp {
    fn drop(&mut self) {
        if let Some(active) = self.active_drag.take() {
            self.comp
                .state
                .cancel_dnd(SERIAL_COUNTER.next_serial(), self.time_ms);
            self.finish_and_destroy_drag_objs(active);
        }
        let extra = std::mem::take(&mut self.extra_wins);
        for (_, entry) in extra {
            entry.handle.destroy_all();
        }
        if self.origin_win.alive {
            self.origin_win.unmap();
            if let Some(shm) = self.origin_win.shm.take() {
                shm.destroy();
            }
            self.origin_win.toplevel.destroy();
            self.origin_win.xdg_surface.destroy();
            self.origin_win.surface.destroy();
            self.origin_win.alive = false;
        }
        if self.target_win.alive {
            self.target_win.unmap();
            if let Some(shm) = self.target_win.shm.take() {
                shm.destroy();
            }
            self.target_win.toplevel.destroy();
            self.target_win.xdg_surface.destroy();
            self.target_win.surface.destroy();
            self.target_win.alive = false;
        }
        self.client_b.data.destroy_old_offers();
        self.locker.cleanup(&mut self.comp);
        self.pump_all();
    }
}

fn map_win(
    comp: &mut IsolatedCompositor,
    client: &mut DragClient,
    size: (i32, i32),
    geom_origin: (i32, i32),
) -> Result<(ToplevelHandle, WindowId), Failure> {
    let before: BTreeSet<WindowId> = comp.state.windows.keys().copied().collect();
    let handle = client.map_toplevel(comp, size, geom_origin);
    let win_id = comp
        .state
        .windows
        .keys()
        .copied()
        .find(|id| !before.contains(id))
        .ok_or_else(|| Failure::assert("map-win-missing", "mapped window id missing"))?;
    Ok((handle, win_id))
}
