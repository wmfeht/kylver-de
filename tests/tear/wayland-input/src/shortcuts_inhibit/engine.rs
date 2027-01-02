// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::fs;

use kylver_compositor::focus::FocusTarget;
use kylver_compositor::ime::has_ime_keyboard_grab;
use kylver_compositor::xwayland::ManagedWindow;
use kylver_core::{Action, CloseOverviewMode, Rect, Size, WindowId};
use kylver_tokens::DEFAULT_RELEASE_CHORD;
use smithay::backend::input::{KeyState, Keycode};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::SERIAL_COUNTER;
use tear_host::Failure;

use super::clients::{InhibitAppClient, LockerClient, OsdShellClient};
use super::probes::{
    probe_already_inhibited_error, probe_double_bound_wl_seat, probe_layer_shell_cannot_inhibit,
    probe_manager_destroy_keeps_inhibitor, probe_release_chord_snapshot_and_aliases,
    probe_surface_gone_cleanup,
};
use super::{ChordChoice, ShortcutsInhibitAction, ShortcutsInhibitSnap};
use crate::ime_vkb::ime_wire::ImeWireClient;
use crate::ime_vkb::vkb_wire::{KeyPressArgs, VkbWireClient};
use kylver_tear_support::wire::IsolatedCompositor;

const OUTPUT_W: i32 = 1280;
const OUTPUT_H: i32 = 720;

const EV_ESC: u32 = 1;
const EV_2: u32 = 3;
const EV_TAB: u32 = 15;
const EV_O: u32 = 24;
const EV_LEFTCTRL: u32 = 29;
const EV_LEFTALT: u32 = 56;
const EV_F2: u32 = 60;
const EV_PAGEUP: u32 = 104;
const EV_PAGEDOWN: u32 = 109;
const EV_INSERT: u32 = 110;
const EV_DELETE: u32 = 111;
const EV_LEFTMETA: u32 = 125;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActiveChord {
    Super,
    CtrlAlt,
    Ctrl,
    CtrlAltDel,
    SuperPgDn,
    SuperPgUp,
    SuperIns,
}

impl ActiveChord {
    fn label(self) -> &'static str {
        match self {
            Self::Super => DEFAULT_RELEASE_CHORD,
            Self::CtrlAlt => "Ctrl+Alt+Escape",
            Self::Ctrl => "Ctrl+Escape",
            Self::CtrlAltDel => "Ctrl+Alt+Del",
            Self::SuperPgDn => "Super+PgDn",
            Self::SuperPgUp => "Super+PgUp",
            Self::SuperIns => "Super+Ins",
        }
    }

    fn evdev_codes(self) -> &'static [u32] {
        match self {
            Self::Super => &[EV_LEFTMETA, EV_ESC],
            Self::CtrlAlt => &[EV_LEFTCTRL, EV_LEFTALT, EV_ESC],
            Self::Ctrl => &[EV_LEFTCTRL, EV_ESC],
            Self::CtrlAltDel => &[EV_LEFTCTRL, EV_LEFTALT, EV_DELETE],
            Self::SuperPgDn => &[EV_LEFTMETA, EV_PAGEDOWN],
            Self::SuperPgUp => &[EV_LEFTMETA, EV_PAGEUP],
            Self::SuperIns => &[EV_LEFTMETA, EV_INSERT],
        }
    }
}

struct ManagedApp {
    client: InhibitAppClient,
    win_id: WindowId,
    surface: WlSurface,
    has_inhibitor: bool,
    active: bool,
    released: bool,
    expected_active_events: usize,
    expected_inactive_events: usize,
}

impl ManagedApp {
    fn connect(comp: &mut IsolatedCompositor, rect: Rect) -> Result<Self, Failure> {
        let existing: BTreeSet<WindowId> = comp.state.windows.keys().copied().collect();
        let client = InhibitAppClient::connect_and_map(comp, (560, 420));
        let win_id = comp
            .state
            .windows
            .keys()
            .copied()
            .find(|id| !existing.contains(id))
            .ok_or_else(|| Failure::assert("window-map", "mapped inhibit app window missing"))?;
        comp.state
            .dispatch(Action::SetFloatingRect { id: win_id, rect });
        comp.settle_animations();
        let surface = comp
            .state
            .windows
            .get(&win_id)
            .and_then(ManagedWindow::wl_surface)
            .ok_or_else(|| Failure::assert("window-surface", "mapped window missing wl_surface"))?;
        Ok(Self {
            client,
            win_id,
            surface,
            has_inhibitor: false,
            active: false,
            released: false,
            expected_active_events: 0,
            expected_inactive_events: 0,
        })
    }

    fn reset_inhibitor_flags(&mut self) {
        self.has_inhibitor = false;
        self.active = false;
        self.released = false;
    }

    fn deactivate_silently(&mut self) {
        self.active = false;
    }
}

pub struct ShortcutsInhibitApp {
    pub comp: IsolatedCompositor,
    apps: [ManagedApp; 2],
    osd: OsdShellClient,
    locker: LockerClient,
    ime: Option<ImeWireClient>,
    vkb: Option<VkbWireClient>,
    focused_app: Option<usize>,
    active_chord: ActiveChord,
    expected_label: String,
    time_ms: u32,
    pub err: Option<Failure>,
}

impl ShortcutsInhibitApp {
    pub fn open() -> Result<Self, Failure> {
        let mut comp = IsolatedCompositor::new(
            "kylver-tear-shortcuts-inhibit",
            Size::new(OUTPUT_W, OUTPUT_H),
            None,
        )?;
        let osd = OsdShellClient::connect(&mut comp);
        let locker = LockerClient::connect(&mut comp);
        let app0 = ManagedApp::connect(&mut comp, Rect::new(40.0, 40.0, 560.0, 420.0))?;
        let app1 = ManagedApp::connect(&mut comp, Rect::new(640.0, 80.0, 560.0, 420.0))?;
        let mut app = Self {
            comp,
            apps: [app0, app1],
            osd,
            locker,
            ime: None,
            vkb: None,
            focused_app: None,
            active_chord: ActiveChord::Super,
            expected_label: DEFAULT_RELEASE_CHORD.to_owned(),
            time_ms: 100,
            err: None,
        };
        app.focus_app(Some(0));
        let _ = app.osd.drain_labels(&mut app.comp);
        Ok(app)
    }

    pub fn step(&mut self, action: ShortcutsInhibitAction) {
        self.err = None;
        self.time_ms = self.time_ms.wrapping_add(16);
        self.dispatch_action(action);
        self.pump_all();
        if self.err.is_none() {
            self.err = self.check_oracle_invariants();
        }
    }

    pub fn snapshot(&self) -> ShortcutsInhibitSnap {
        ShortcutsInhibitSnap {
            focused_app: self.focused_app.map(|i| i as u8),
            overview_active: self.comp.state.core.is_overview_active(),
            locked: self.comp.state.core.is_locked(),
            ime_grab: has_ime_keyboard_grab(&self.comp.state),
            app0_inhibited: self.apps[0].has_inhibitor,
            app0_active: self.apps[0].active,
            app0_released: self.apps[0].released,
            app1_inhibited: self.apps[1].has_inhibitor,
            app1_active: self.apps[1].active,
            app1_released: self.apps[1].released,
            chord: self.expected_label.clone(),
        }
    }

    fn dispatch_action(&mut self, action: ShortcutsInhibitAction) {
        match action {
            ShortcutsInhibitAction::FocusApp(target) => self.focus_app(target.map(usize::from)),
            ShortcutsInhibitAction::CreateInhibitor { app } => {
                self.create_inhibitor(usize::from(app));
            }
            ShortcutsInhibitAction::DestroyInhibitor { app } => {
                self.destroy_inhibitor(usize::from(app));
            }
            ShortcutsInhibitAction::RecreateInhibitor { app } => {
                self.destroy_inhibitor(usize::from(app));
                self.create_inhibitor(usize::from(app));
            }
            ShortcutsInhibitAction::UnmapSurface { app } => self.unmap_surface(usize::from(app)),
            ShortcutsInhibitAction::RemapSurface { app } => self.remap_surface(usize::from(app)),
            ShortcutsInhibitAction::DestroySurface { app } => {
                self.destroy_surface(usize::from(app));
            }
            ShortcutsInhibitAction::DisconnectAndReconnect { app } => {
                self.disconnect_and_reconnect(usize::from(app));
            }
            ShortcutsInhibitAction::PressSuperO => self.press_super_o(),
            ShortcutsInhibitAction::PressSuper2 => self.press_super_2(),
            ShortcutsInhibitAction::PressAltTab => self.press_alt_tab(),
            ShortcutsInhibitAction::PressSuperEscape => self.press_super_escape(),
            ShortcutsInhibitAction::PressActiveReleaseChordWithRepeat => {
                self.press_active_release_chord_with_repeat();
            }
            ShortcutsInhibitAction::PressVtSwitchF2 => self.press_vt_switch_f2(),
            ShortcutsInhibitAction::SetReleaseChord { kind } => self.set_release_chord(kind),
            ShortcutsInhibitAction::ToggleOverview => self.toggle_overview(),
            ShortcutsInhibitAction::ExtLock => self.ext_lock(),
            ShortcutsInhibitAction::ExtUnlock => self.ext_unlock(),
            ShortcutsInhibitAction::CompositorLock => self.compositor_lock(),
            ShortcutsInhibitAction::AdminUnlock => self.admin_unlock(),
            ShortcutsInhibitAction::ImeConnectAndGrab => self.ime_connect_and_grab(),
            ShortcutsInhibitAction::ImeReleaseAndDisconnect => self.ime_release_and_disconnect(),
            ShortcutsInhibitAction::VkbSuperO => self.vkb_super_o(),
            ShortcutsInhibitAction::ProbeAlreadyInhibitedError => {
                self.err = probe_already_inhibited_error(&mut self.comp);
            }
            ShortcutsInhibitAction::ProbeManagerDestroyKeepsInhibitor => {
                self.err = probe_manager_destroy_keeps_inhibitor(&mut self.comp);
            }
            ShortcutsInhibitAction::ProbeLayerShellCannotInhibit => {
                self.err = probe_layer_shell_cannot_inhibit();
            }
            ShortcutsInhibitAction::ProbeDoubleBoundSeat => {
                self.err = probe_double_bound_wl_seat();
            }
            ShortcutsInhibitAction::ProbeReleaseChordSnapshotAndAliases => {
                self.err = probe_release_chord_snapshot_and_aliases();
            }
            ShortcutsInhibitAction::ProbeSurfaceGoneCleanup => {
                self.err = probe_surface_gone_cleanup();
            }
            ShortcutsInhibitAction::TeardownAndVerifyClean => self.teardown_and_verify_clean(),
        }
    }

    fn pump_all(&mut self) {
        self.comp.dispatch();
        self.apps[0].client.pump(&mut self.comp);
        self.apps[1].client.pump(&mut self.comp);
        self.osd.pump(&mut self.comp);
        self.locker.pump(&mut self.comp);
        if let Some(ime) = self.ime.as_mut() {
            ime.drain(&mut self.comp);
        }
        if let Some(vkb) = self.vkb.as_mut() {
            vkb.drain(&mut self.comp);
        }
    }

    fn is_desktop_interactive(&self) -> bool {
        !self.comp.state.core.is_locked() && !self.comp.state.core.is_overview_active()
    }

    fn focused_inhibited(&self) -> Option<usize> {
        if !self.is_desktop_interactive() {
            return None;
        }
        let idx = self.focused_app?;
        self.apps[idx].active.then_some(idx)
    }

    fn set_error(&mut self, check: &'static str, msg: impl Into<String>) {
        if self.err.is_none() {
            self.err = Some(Failure::assert(check, msg.into()));
        }
    }

    fn focus_app(&mut self, target: Option<usize>) {
        if self.comp.state.core.is_locked() {
            return;
        }
        let target = target.filter(|&i| i < 2);
        if let Some(idx) = target
            && (!self.apps[idx].client.mapped || !self.apps[idx].client.surface_alive)
        {
            return;
        }
        let _ = self.osd.drain_labels(&mut self.comp);
        match target {
            Some(idx) => {
                let win_id = self.apps[idx].win_id;
                let ok = self.comp.state.focus_window(win_id);
                if !ok {
                    return;
                }
                if self.comp.state.keyboard.current_focus().is_none()
                    && !self.comp.state.core.is_overview_active()
                    && !self.comp.state.core.is_locked()
                {
                    let kbd = self.comp.state.keyboard.clone();
                    kbd.set_focus(
                        &mut self.comp.state,
                        Some(FocusTarget::Wayland(self.apps[idx].surface.clone())),
                        SERIAL_COUNTER.next_serial(),
                    );
                }
            }
            None => {
                let kbd = self.comp.state.keyboard.clone();
                kbd.set_focus(&mut self.comp.state, None, SERIAL_COUNTER.next_serial());
            }
        }
        self.pump_all();
        self.reconcile_focus_transition(target);
        let osd_labels = self.osd.drain_labels(&mut self.comp);
        self.assert_no_restored_osd(&osd_labels, "focus-transition-no-restored-osd");
    }

    fn reconcile_focus_transition(&mut self, next: Option<usize>) {
        let prev = self.focused_app;
        self.focused_app = next;
        if prev != next {
            if let Some(old_idx) = prev {
                self.apps[old_idx].deactivate_silently();
            }
            for (i, app) in self.apps.iter_mut().enumerate() {
                if Some(i) != next {
                    app.released = false;
                }
            }
        }
        if self.comp.state.core.is_locked() {
            for app in &mut self.apps {
                app.deactivate_silently();
            }
            return;
        }
        // Overview temporarily restores compositor ownership without clearing active_by_seat (#904 M3).
        if self.comp.state.core.is_overview_active() {
            return;
        }
        if let Some(idx) = next
            && self.apps[idx].has_inhibitor
            && !self.apps[idx].active
            && !self.apps[idx].released
            && self.apps[idx].client.surface_alive
            && self.apps[idx].client.mapped
        {
            self.apps[idx].active = true;
            self.apps[idx].expected_active_events += 1;
        }
    }

    fn create_inhibitor(&mut self, idx: usize) {
        if idx >= 2 || self.apps[idx].has_inhibitor || !self.apps[idx].client.surface_alive {
            return;
        }
        let _ = self.osd.drain_labels(&mut self.comp);
        if !self.apps[idx].client.create_inhibitor(&mut self.comp) {
            return;
        }
        self.apps[idx].has_inhibitor = true;
        self.apps[idx].released = false;
        let should_activate = self.is_desktop_interactive()
            && self.focused_app == Some(idx)
            && self.apps[idx].client.mapped;
        if should_activate {
            self.apps[idx].active = true;
            self.apps[idx].expected_active_events += 1;
            let labels = self.osd.drain_labels(&mut self.comp);
            self.assert_inhibited_osd(&labels);
        } else {
            let labels = self.osd.drain_labels(&mut self.comp);
            self.assert_no_restored_osd(&labels, "inactive-create-no-osd");
        }
    }

    fn destroy_inhibitor(&mut self, idx: usize) {
        if idx >= 2 || !self.apps[idx].has_inhibitor {
            return;
        }
        let _ = self.osd.drain_labels(&mut self.comp);
        if self.apps[idx].client.destroy_inhibitor(&mut self.comp) {
            self.apps[idx].reset_inhibitor_flags();
            let labels = self.osd.drain_labels(&mut self.comp);
            self.assert_no_restored_osd(&labels, "destroy-inhibitor-silent");
        }
    }

    fn unmap_surface(&mut self, idx: usize) {
        if idx >= 2 || !self.apps[idx].client.mapped || !self.apps[idx].client.surface_alive {
            return;
        }
        let _ = self.osd.drain_labels(&mut self.comp);
        self.apps[idx].client.unmap(&mut self.comp);
        self.apps[idx].active = false;
        self.apps[idx].released = false;
        self.sync_focused_app_from_compositor();
        let labels = self.osd.drain_labels(&mut self.comp);
        self.assert_no_restored_osd(&labels, "unmap-silent");
    }

    fn remap_surface(&mut self, idx: usize) {
        if idx >= 2 || self.apps[idx].client.mapped || !self.apps[idx].client.surface_alive {
            return;
        }
        let existing: BTreeSet<WindowId> = self.comp.state.windows.keys().copied().collect();
        self.apps[idx].client.remap(&mut self.comp);
        if let Some(new_id) = self
            .comp
            .state
            .windows
            .keys()
            .copied()
            .find(|id| !existing.contains(id))
        {
            self.apps[idx].win_id = new_id;
            let rect = if idx == 0 {
                Rect::new(40.0, 40.0, 560.0, 420.0)
            } else {
                Rect::new(640.0, 80.0, 560.0, 420.0)
            };
            self.comp
                .state
                .dispatch(Action::SetFloatingRect { id: new_id, rect });
            self.comp.settle_animations();
        }
        self.pump_all();
        self.sync_focused_app_from_compositor();
    }

    fn destroy_surface(&mut self, idx: usize) {
        if idx >= 2 || !self.apps[idx].client.surface_alive {
            return;
        }
        let _ = self.osd.drain_labels(&mut self.comp);
        self.apps[idx].client.destroy_surface(&mut self.comp);
        self.apps[idx].active = false;
        self.apps[idx].released = false;
        self.sync_focused_app_from_compositor();
        let labels = self.osd.drain_labels(&mut self.comp);
        self.assert_no_restored_osd(&labels, "destroy-surface-silent");
    }

    fn disconnect_and_reconnect(&mut self, idx: usize) {
        if idx >= 2 {
            return;
        }
        let _ = self.osd.drain_labels(&mut self.comp);
        let rect = if idx == 0 {
            Rect::new(40.0, 40.0, 560.0, 420.0)
        } else {
            Rect::new(640.0, 80.0, 560.0, 420.0)
        };
        let replacement = match ManagedApp::connect(&mut self.comp, rect) {
            Ok(app) => app,
            Err(failure) => {
                self.err = Some(failure);
                return;
            }
        };
        let old = std::mem::replace(&mut self.apps[idx], replacement);
        drop(old);
        self.pump_all();
        self.sync_focused_app_from_compositor();
        let labels = self.osd.drain_labels(&mut self.comp);
        self.assert_no_restored_osd(&labels, "disconnect-silent");
    }

    fn sync_focused_app_from_compositor(&mut self) {
        let current = self.comp.state.keyboard.current_focus();
        let matched = current.as_ref().and_then(|target| match target {
            FocusTarget::Wayland(wl) => self.apps.iter().position(|app| app.surface == *wl),
            _ => None,
        });
        if matched != self.focused_app {
            self.reconcile_focus_transition(matched);
        }
    }

    fn sync_after_overview_close(&mut self) {
        let prev = self.focused_app;
        self.sync_focused_app_from_compositor();
        if self.focused_app == prev {
            self.reconcile_focus_transition(self.focused_app);
        }
    }

    fn raw_key(&mut self, evdev: u32, pressed: bool) {
        let st = if pressed {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        self.time_ms = self.time_ms.wrapping_add(1);
        self.comp
            .state
            .handle_key_event(Keycode::new(evdev + 8), st, self.time_ms);
        self.pump_all();
    }

    fn press_chord(&mut self, codes: &[u32]) {
        for &c in codes {
            self.raw_key(c, true);
        }
        for &c in codes.iter().rev() {
            self.raw_key(c, false);
        }
    }

    fn clear_client_key_logs(&mut self) {
        for app in &mut self.apps {
            app.client.state.key_events.clear();
        }
    }

    fn press_super_o(&mut self) {
        if self.comp.state.core.is_locked() {
            return;
        }
        let was_overview = self.comp.state.core.is_overview_active();
        let inhibited = self.focused_inhibited();
        self.clear_client_key_logs();
        self.press_chord(&[EV_LEFTMETA, EV_O]);

        if let Some(idx) = inhibited {
            if self.comp.state.core.is_overview_active() != was_overview {
                self.set_error(
                    "super-o-bypassed-overview",
                    "Super+O toggled Overview while keyboard shortcuts were inhibited",
                );
                return;
            }
            if !has_ime_keyboard_grab(&self.comp.state) {
                let pressed: Vec<u32> = self.apps[idx]
                    .client
                    .state
                    .key_events
                    .iter()
                    .filter(|(_, down)| *down)
                    .map(|(k, _)| *k)
                    .collect();
                if !pressed.contains(&EV_LEFTMETA) || !pressed.contains(&EV_O) {
                    self.set_error(
                        "super-o-forwarded-to-client",
                        format!("inhibited app {idx} did not receive Super+O: {pressed:?}"),
                    );
                }
            }
        } else if !was_overview && !self.comp.state.core.is_overview_active() {
            self.set_error(
                "super-o-restored-opens-overview",
                "Super+O did not open Overview while compositor owned shortcuts",
            );
        }
        if was_overview && !self.comp.state.core.is_overview_active() {
            let was_active = [self.apps[0].active, self.apps[1].active];
            let _ = self.osd.drain_labels(&mut self.comp);
            self.sync_after_overview_close();
            let labels = self.osd.drain_labels(&mut self.comp);
            self.assert_no_restored_osd(&labels, "overview-close-super-o-no-restored-osd");
            if self.focused_app.is_some_and(|idx| was_active[idx]) {
                self.assert_no_inhibited_osd(
                    &labels,
                    "overview-close-super-o-no-dup-inhibited-osd",
                );
            }
        }
    }

    fn press_super_2(&mut self) {
        if !self.is_desktop_interactive() {
            return;
        }
        let before_ws = self.comp.state.core.active_workspace();
        let inhibited = self.focused_inhibited();
        self.clear_client_key_logs();
        self.press_chord(&[EV_LEFTMETA, EV_2]);

        if let Some(idx) = inhibited {
            if self.comp.state.core.active_workspace() != before_ws {
                self.set_error(
                    "super-2-bypassed-workspace-switch",
                    "Super+2 switched workspace while keyboard shortcuts were inhibited",
                );
                return;
            }
            if !has_ime_keyboard_grab(&self.comp.state) {
                let pressed: Vec<u32> = self.apps[idx]
                    .client
                    .state
                    .key_events
                    .iter()
                    .filter(|(_, down)| *down)
                    .map(|(k, _)| *k)
                    .collect();
                if !pressed.contains(&EV_2) {
                    self.set_error(
                        "super-2-forwarded-to-client",
                        format!("inhibited app {idx} did not receive Super+2: {pressed:?}"),
                    );
                }
            }
        } else {
            let after_ws = self.comp.state.core.active_workspace();
            if after_ws != 2 {
                self.set_error(
                    "super-2-switches-workspace",
                    format!("Super+2 expected workspace 2 when not inhibited, got {after_ws}"),
                );
            }
            self.sync_focused_app_from_compositor();
        }
    }

    fn press_alt_tab(&mut self) {
        if !self.is_desktop_interactive() {
            return;
        }
        let Some(idx) = self.focused_inhibited() else {
            return;
        };
        if has_ime_keyboard_grab(&self.comp.state) {
            return;
        }
        self.clear_client_key_logs();
        self.press_chord(&[EV_LEFTALT, EV_TAB]);
        let pressed: Vec<u32> = self.apps[idx]
            .client
            .state
            .key_events
            .iter()
            .filter(|(_, down)| *down)
            .map(|(k, _)| *k)
            .collect();
        if !pressed.contains(&EV_LEFTALT) || !pressed.contains(&EV_TAB) {
            self.set_error(
                "alt-tab-forwarded-to-client",
                format!("inhibited app {idx} did not receive Alt+Tab: {pressed:?}"),
            );
        }
    }

    fn press_super_escape(&mut self) {
        if !self.is_desktop_interactive() {
            return;
        }
        let _ = self.osd.drain_labels(&mut self.comp);
        self.clear_client_key_logs();
        let inhibited = self.focused_inhibited();
        let is_release = self.active_chord == ActiveChord::Super;
        self.press_chord(&[EV_LEFTMETA, EV_ESC]);

        if let Some(idx) = inhibited {
            if self.comp.state.core.is_locked() {
                self.set_error(
                    "super-escape-must-not-lock-when-inhibited",
                    "Super+Escape locked session while shortcuts were inhibited",
                );
                return;
            }
            if is_release {
                self.apps[idx].active = false;
                self.apps[idx].released = true;
                self.apps[idx].expected_inactive_events += 1;
                let labels = self.osd.drain_labels(&mut self.comp);
                self.assert_restored_osd(&labels);
                if self.apps[idx]
                    .client
                    .state
                    .key_events
                    .iter()
                    .any(|(k, _)| *k == EV_ESC)
                {
                    self.set_error(
                        "super-escape-swallows-escape",
                        "release chord Super+Escape leaked Escape to inhibited client",
                    );
                }
            } else if !has_ime_keyboard_grab(&self.comp.state)
                && !self.apps[idx]
                    .client
                    .state
                    .key_events
                    .contains(&(EV_ESC, true))
            {
                self.set_error(
                    "non-release-super-escape-forwards",
                    "Super+Escape did not forward to client when custom release chord is active",
                );
            }
        } else if !self.comp.state.core.is_locked() {
            self.set_error(
                "super-escape-locks-when-compositor-owns",
                "Super+Escape did not lock session while compositor owned shortcuts",
            );
        } else {
            self.focused_app = None;
            for app in &mut self.apps {
                app.deactivate_silently();
                app.released = false;
            }
        }
    }

    fn press_active_release_chord_with_repeat(&mut self) {
        if !self.is_desktop_interactive() {
            return;
        }
        let Some(idx) = self.focused_inhibited() else {
            return;
        };
        let codes = self.active_chord.evdev_codes();
        let trigger = *codes.last().expect("chord trigger");
        let _ = self.osd.drain_labels(&mut self.comp);
        self.clear_client_key_logs();

        for &mod_code in &codes[..codes.len() - 1] {
            self.raw_key(mod_code, true);
        }
        self.raw_key(trigger, true);
        // Repeat press while held must stay swallowed and must not lock the session.
        self.raw_key(trigger, true);
        for &c in codes.iter().rev() {
            self.raw_key(c, false);
        }

        if self.comp.state.core.is_locked() {
            self.set_error(
                "release-chord-repeat-must-not-lock",
                "held release chord repeat locked session",
            );
            return;
        }
        self.apps[idx].active = false;
        self.apps[idx].released = true;
        self.apps[idx].expected_inactive_events += 1;

        if self.apps[idx]
            .client
            .state
            .key_events
            .iter()
            .any(|(k, _)| *k == trigger)
        {
            self.set_error(
                "release-chord-swallows-trigger",
                format!(
                    "release chord {} leaked trigger key {trigger} to client (ime_grab={})",
                    self.active_chord.label(),
                    has_ime_keyboard_grab(&self.comp.state)
                ),
            );
            return;
        }
        let labels = self.osd.drain_labels(&mut self.comp);
        self.assert_restored_osd(&labels);
        if self.apps[idx].client.state.inactive_events != self.apps[idx].expected_inactive_events {
            self.set_error(
                "release-chord-emits-inactive",
                format!(
                    "release chord {} (ime_grab={}) expected {} inactive events on app {idx}, got {}",
                    self.active_chord.label(),
                    has_ime_keyboard_grab(&self.comp.state),
                    self.apps[idx].expected_inactive_events,
                    self.apps[idx].client.state.inactive_events
                ),
            );
        }
    }

    fn press_vt_switch_f2(&mut self) {
        if self.comp.state.core.is_locked() {
            return;
        }
        self.clear_client_key_logs();
        let inhibited = self.focused_inhibited();
        self.press_chord(&[EV_LEFTCTRL, EV_LEFTALT, EV_F2]);
        if self.comp.state.take_pending_vt_switch() != Some(2) {
            self.set_error(
                "vt-switch-unconditional",
                "Ctrl+Alt+F2 failed to request VT 2 switch",
            );
            return;
        }
        if let Some(idx) = inhibited
            && self.apps[idx]
                .client
                .state
                .key_events
                .iter()
                .any(|(k, _)| *k == EV_F2)
        {
            self.set_error(
                "vt-switch-never-leaks-f2",
                "Ctrl+Alt+F2 leaked F2 to inhibited client",
            );
        }
    }

    fn set_release_chord(&mut self, kind: ChordChoice) {
        let res = match kind {
            ChordChoice::DefaultSuperEsc => {
                self.active_chord = ActiveChord::Super;
                self.expected_label = DEFAULT_RELEASE_CHORD.to_owned();
                self.comp.state.update_input_override(|ov| {
                    ov.shortcuts.get_or_insert_default().release_chord =
                        Some(DEFAULT_RELEASE_CHORD.to_owned());
                })
            }
            ChordChoice::CtrlAltEsc => {
                self.active_chord = ActiveChord::CtrlAlt;
                self.expected_label = "Ctrl+Alt+Escape".to_owned();
                self.comp.state.update_input_override(|ov| {
                    ov.shortcuts.get_or_insert_default().release_chord =
                        Some("Ctrl+Alt+Escape".to_owned());
                })
            }
            ChordChoice::CtrlEscDiskReload => {
                self.active_chord = ActiveChord::Ctrl;
                self.expected_label = "Ctrl+Escape".to_owned();
                let path = self.comp._tmp.path().join("input.toml");
                if let Err(err) = fs::write(&path, "[shortcuts]\nrelease_chord = \"Ctrl+Escape\"\n")
                {
                    self.set_error("write-input-toml", format!("write input.toml: {err}"));
                    return;
                }
                self.comp
                    .state
                    .reload_input_config()
                    .map(|_| self.comp.state.input_store.snapshot())
            }
            ChordChoice::ModEscAlias => {
                self.active_chord = ActiveChord::Super;
                self.expected_label = "Mod+Esc".to_owned();
                self.comp.state.update_input_override(|ov| {
                    ov.shortcuts.get_or_insert_default().release_chord = Some("Mod+Esc".to_owned());
                })
            }
            ChordChoice::CtrlAltDelAlias => {
                self.active_chord = ActiveChord::CtrlAltDel;
                self.expected_label = "Ctrl+Alt+Del".to_owned();
                self.comp.state.update_input_override(|ov| {
                    ov.shortcuts.get_or_insert_default().release_chord =
                        Some("Ctrl+Alt+Del".to_owned());
                })
            }
            ChordChoice::SuperPgDnAlias => {
                self.active_chord = ActiveChord::SuperPgDn;
                self.expected_label = "Super+PgDn".to_owned();
                self.comp.state.update_input_override(|ov| {
                    ov.shortcuts.get_or_insert_default().release_chord =
                        Some("Super+PgDn".to_owned());
                })
            }
            ChordChoice::SuperPgUpAlias => {
                self.active_chord = ActiveChord::SuperPgUp;
                self.expected_label = "Super+PgUp".to_owned();
                self.comp.state.update_input_override(|ov| {
                    ov.shortcuts.get_or_insert_default().release_chord =
                        Some("Super+PgUp".to_owned());
                })
            }
            ChordChoice::SuperInsAlias => {
                self.active_chord = ActiveChord::SuperIns;
                self.expected_label = "Super+Ins".to_owned();
                self.comp.state.update_input_override(|ov| {
                    ov.shortcuts.get_or_insert_default().release_chord =
                        Some("Super+Ins".to_owned());
                })
            }
            ChordChoice::InvalidUnknownKeysym
            | ChordChoice::InvalidModifierShift
            | ChordChoice::InvalidModifierLock
            | ChordChoice::InvalidModifierLevel5 => {
                let raw = match kind {
                    ChordChoice::InvalidUnknownKeysym => "Super+Ecsape",
                    ChordChoice::InvalidModifierShift => "Super+Shift_L",
                    ChordChoice::InvalidModifierLock => "Super+Caps_Lock",
                    ChordChoice::InvalidModifierLevel5 => "Super+ISO_Level5_Shift",
                    _ => unreachable!(),
                };
                self.active_chord = ActiveChord::Super;
                self.expected_label = DEFAULT_RELEASE_CHORD.to_owned();
                let res = self.comp.state.update_input_override(|ov| {
                    ov.shortcuts.get_or_insert_default().release_chord = Some(raw.to_owned());
                });
                if let Err(err) = res {
                    self.set_error("set-release-chord", format!("config reload failed: {err}"));
                }
                return;
            }
            ChordChoice::InvalidEmpty
            | ChordChoice::InvalidBareEscape
            | ChordChoice::InvalidShiftOnly
            | ChordChoice::InvalidMultiKey => {
                let raw = match kind {
                    ChordChoice::InvalidEmpty => "",
                    ChordChoice::InvalidBareEscape => "Escape",
                    ChordChoice::InvalidShiftOnly => "Shift+A",
                    ChordChoice::InvalidMultiKey => "Super+A+B",
                    _ => unreachable!(),
                };
                self.active_chord = ActiveChord::Super;
                self.expected_label = DEFAULT_RELEASE_CHORD.to_owned();
                let res = self.comp.state.update_input_override(|ov| {
                    ov.shortcuts.get_or_insert_default().release_chord = Some(raw.to_owned());
                });
                if let Err(err) = res {
                    self.set_error("set-release-chord", format!("config reload failed: {err}"));
                    return;
                }
                let snap = self.comp.state.input_store.snapshot();
                if snap.rejected_release_chord.as_deref() != Some(raw) {
                    self.set_error(
                        "release-chord-rejected-tracked",
                        format!(
                            "expected rejected_release_chord={raw:?}, got {:?}",
                            snap.rejected_release_chord
                        ),
                    );
                    return;
                }
                if snap.config.shortcuts.release_chord != self.expected_label {
                    self.set_error(
                        "release-chord-config-normalized",
                        format!(
                            "expected normalized release_chord {:?}, got {:?}",
                            self.expected_label, snap.config.shortcuts.release_chord
                        ),
                    );
                }
                return;
            }
        };
        if let Err(err) = res {
            self.set_error("set-release-chord", format!("config reload failed: {err}"));
            return;
        }
        let snap = self.comp.state.input_store.snapshot();
        if snap.rejected_release_chord.is_some() {
            self.set_error(
                "valid-release-chord-not-rejected",
                format!(
                    "expected rejected_release_chord=None for {:?}, got {:?}",
                    self.expected_label, snap.rejected_release_chord
                ),
            );
            return;
        }
        let configured = snap.config.shortcuts.release_chord;
        if configured != self.expected_label {
            self.set_error(
                "release-chord-config-normalized",
                format!(
                    "expected normalized release_chord {:?}, got {configured:?}",
                    self.expected_label
                ),
            );
        }
    }

    fn toggle_overview(&mut self) {
        if self.comp.state.core.is_locked() {
            return;
        }
        let _ = self.osd.drain_labels(&mut self.comp);
        if self.comp.state.core.is_overview_active() {
            let was_active = [self.apps[0].active, self.apps[1].active];
            self.comp.state.dispatch(Action::CloseOverview {
                mode: CloseOverviewMode::Cancel,
            });
            self.pump_all();
            self.sync_after_overview_close();
            let labels = self.osd.drain_labels(&mut self.comp);
            self.assert_no_restored_osd(&labels, "overview-close-silent");
            if self.focused_app.is_some_and(|idx| was_active[idx]) {
                self.assert_no_inhibited_osd(&labels, "overview-close-no-dup-inhibited-osd");
            }
        } else {
            self.comp.state.dispatch(Action::OpenOverview);
            self.pump_all();
            let labels = self.osd.drain_labels(&mut self.comp);
            self.assert_no_restored_osd(&labels, "overview-open-silent");
            self.assert_no_inhibited_osd(&labels, "overview-open-no-inhibited-osd");
        }
    }

    fn ext_lock(&mut self) {
        if self.comp.state.core.is_locked() || self.locker.has_active_lock() {
            return;
        }
        let _ = self.osd.drain_labels(&mut self.comp);
        if !self.locker.lock(&mut self.comp) {
            return;
        }
        self.focused_app = None;
        for app in &mut self.apps {
            app.deactivate_silently();
            app.released = false;
        }
        let labels = self.osd.drain_labels(&mut self.comp);
        self.assert_no_restored_osd(&labels, "ext-lock-silent");
    }

    fn ext_unlock(&mut self) {
        if !self.locker.has_active_lock() {
            return;
        }
        let _ = self.osd.drain_labels(&mut self.comp);
        let _ = self.locker.unlock(&mut self.comp);
        self.sync_focused_app_from_compositor();
    }

    fn compositor_lock(&mut self) {
        if self.comp.state.core.is_locked() {
            return;
        }
        let _ = self.osd.drain_labels(&mut self.comp);
        self.comp.state.dispatch(Action::LockSession);
        self.pump_all();
        self.focused_app = None;
        for app in &mut self.apps {
            app.deactivate_silently();
            app.released = false;
        }
        let labels = self.osd.drain_labels(&mut self.comp);
        self.assert_no_restored_osd(&labels, "compositor-lock-silent");
    }

    fn admin_unlock(&mut self) {
        if !self.comp.state.core.is_locked() {
            return;
        }
        let _ = self.osd.drain_labels(&mut self.comp);
        let _ = self.comp.state.admin_unlock_from_logind();
        self.locker.drop_handle();
        self.pump_all();
        self.sync_focused_app_from_compositor();
    }

    fn ime_connect_and_grab(&mut self) {
        if self.comp.state.core.is_locked() {
            return;
        }
        if self.ime.is_none() {
            self.ime = Some(ImeWireClient::connect(&mut self.comp, true));
        }
        if let Some(ime) = self.ime.as_mut() {
            ime.grab_keyboard(&mut self.comp);
        }
    }

    fn ime_release_and_disconnect(&mut self) {
        if let Some(ime) = self.ime.as_mut() {
            ime.release_keyboard_grab(&mut self.comp);
        }
        self.ime = None;
        self.pump_all();
    }

    fn vkb_super_o(&mut self) {
        if !self.is_desktop_interactive() {
            return;
        }
        if self.vkb.is_none() {
            let mut vkb = VkbWireClient::connect(&mut self.comp);
            vkb.upload_keymap(&mut self.comp, "us");
            self.vkb = Some(vkb);
        }
        let was_overview = self.comp.state.core.is_overview_active();
        let inhibited = self.focused_inhibited();
        let time = self.time_ms;
        if let Some(vkb) = self.vkb.as_mut() {
            vkb.send_key(
                &mut self.comp,
                KeyPressArgs {
                    time,
                    key: EV_LEFTMETA,
                    down: true,
                },
            );
            vkb.send_key(
                &mut self.comp,
                KeyPressArgs {
                    time: time + 1,
                    key: EV_O,
                    down: true,
                },
            );
            vkb.send_key(
                &mut self.comp,
                KeyPressArgs {
                    time: time + 2,
                    key: EV_O,
                    down: false,
                },
            );
            vkb.send_key(
                &mut self.comp,
                KeyPressArgs {
                    time: time + 3,
                    key: EV_LEFTMETA,
                    down: false,
                },
            );
        }
        if inhibited.is_some() && self.comp.state.core.is_overview_active() != was_overview {
            self.set_error(
                "vkb-super-o-respects-inhibition",
                "virtual keyboard Super+O toggled Overview while shortcuts were inhibited",
            );
        } else if !was_overview && self.comp.state.core.is_overview_active() {
            for app in &mut self.apps {
                app.deactivate_silently();
            }
        }
    }

    fn teardown_and_verify_clean(&mut self) {
        if self.locker.has_active_lock() {
            let _ = self.locker.unlock(&mut self.comp);
        } else if self.comp.state.core.is_locked() {
            let _ = self.comp.state.admin_unlock_from_logind();
        }
        let closed_overview = if self.comp.state.core.is_overview_active() {
            self.comp.state.dispatch(Action::CloseOverview {
                mode: CloseOverviewMode::Cancel,
            });
            true
        } else {
            false
        };
        self.ime = None;
        self.vkb = None;
        self.pump_all();
        if closed_overview {
            self.sync_after_overview_close();
        } else {
            self.sync_focused_app_from_compositor();
        }
        let seat_pressed = self.comp.state.keyboard.pressed_keys();
        if !seat_pressed.is_empty() {
            self.set_error(
                "no-stuck-seat-keys",
                format!("stuck seat keys after teardown: {seat_pressed:?}"),
            );
        }
        let mods = self.comp.state.keyboard.modifier_state();
        if mods.ctrl || mods.alt || mods.shift || mods.logo {
            self.set_error(
                "no-stuck-modifiers",
                format!("stuck transient modifiers after teardown: {mods:?}"),
            );
        }
    }

    fn assert_inhibited_osd(&mut self, labels: &[String]) {
        let needle = format!(
            "Shortcuts inhibited — press {} to release",
            self.expected_label
        );
        if !labels.iter().any(|l| l == &needle) {
            self.set_error(
                "osd-inhibited-label",
                format!("expected OSD {needle:?}, got {labels:?}"),
            );
        }
    }

    fn assert_restored_osd(&mut self, labels: &[String]) {
        if !labels.iter().any(|l| l == "Shortcuts restored") {
            self.set_error(
                "osd-restored-label",
                format!("expected OSD \"Shortcuts restored\", got {labels:?}"),
            );
        }
    }

    fn assert_no_restored_osd(&mut self, labels: &[String], check: &'static str) {
        if labels.iter().any(|l| l == "Shortcuts restored") {
            self.set_error(
                check,
                format!("unexpected \"Shortcuts restored\" OSD on silent transition: {labels:?}"),
            );
        }
    }

    fn assert_no_inhibited_osd(&mut self, labels: &[String], check: &'static str) {
        if labels
            .iter()
            .any(|l| l.starts_with("Shortcuts inhibited — press "))
        {
            self.set_error(
                check,
                format!("unexpected duplicate \"Shortcuts inhibited\" OSD: {labels:?}"),
            );
        }
    }

    fn check_oracle_invariants(&self) -> Option<Failure> {
        for (i, app) in self.apps.iter().enumerate() {
            if let Some(err) = app.client.conn.protocol_error() {
                return Some(Failure::assert(
                    "app-no-protocol-errors",
                    format!("app {i} hit unexpected wl_display.error: {err:?}"),
                ));
            }
            if app.client.state.active_events != app.expected_active_events {
                return Some(Failure::assert(
                    "active-event-count-matches-oracle",
                    format!(
                        "app {i} active_events mismatch: expected {}, got {}",
                        app.expected_active_events, app.client.state.active_events
                    ),
                ));
            }
            if app.client.state.inactive_events != app.expected_inactive_events {
                return Some(Failure::assert(
                    "inactive-event-count-matches-oracle",
                    format!(
                        "app {i} inactive_events mismatch: expected {}, got {}",
                        app.expected_inactive_events, app.client.state.inactive_events
                    ),
                ));
            }
        }
        if let Some(ime) = self.ime.as_ref()
            && !ime.display_errors.is_empty()
        {
            return Some(Failure::assert(
                "ime-no-protocol-errors",
                format!("IME hit wl_display.error: {:?}", ime.display_errors),
            ));
        }
        if let Some(vkb) = self.vkb.as_ref()
            && !vkb.display_errors.is_empty()
        {
            return Some(Failure::assert(
                "vkb-no-protocol-errors",
                format!("VKB hit wl_display.error: {:?}", vkb.display_errors),
            ));
        }
        let active_count = self.apps.iter().filter(|a| a.active).count();
        if active_count > 1 {
            return Some(Failure::assert(
                "single-active-inhibitor",
                format!("oracle invariant violated: {active_count} active inhibitors"),
            ));
        }
        None
    }
}

impl Drop for ShortcutsInhibitApp {
    fn drop(&mut self) {
        self.ime = None;
        self.vkb = None;
        let _ = self.locker.unlock(&mut self.comp);
        for app in &mut self.apps {
            app.client.buffer.destroy();
            app.client._pool.destroy();
            if app.client.surface_alive {
                app.client.surface.destroy();
                app.client.surface_alive = false;
            }
            app.client.pump(&mut self.comp);
        }
        self.comp.dispatch();
    }
}
