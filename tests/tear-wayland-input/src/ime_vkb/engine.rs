// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;

use kylver_compositor::focus::FocusTarget;
use kylver_compositor::ime::has_ime_keyboard_grab;
use kylver_compositor::xwayland::ManagedWindow;
use kylver_core::{Action, Rect, Size, WindowId};
use smithay::backend::input::{KeyState, Keycode};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::SERIAL_COUNTER;
use tear_host::Failure;
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
    ChangeCause, ContentHint, ContentPurpose,
};

use super::checks::{check_step_invariants, verify_clean_keyboard_state};
use super::ime_wire::{CompositionSpec, ImeWireClient};
use super::text_client::TextAppClient;
use super::vkb_wire::{KeyPressArgs, VkbModMask, VkbWireClient};
use super::{ImeVkbAction, ImeVkbSnap, KeymapKind};
use crate::wire::IsolatedCompositor;

pub const OUTPUT_W: i32 = 1280;
pub const OUTPUT_H: i32 = 720;

struct TextUpdateSpec<'a> {
    app_idx: usize,
    surrounding: &'a str,
    cursor: (i32, i32, i32, i32),
    hint_password: bool,
}

pub struct ImeVkbApp {
    pub comp: IsolatedCompositor,
    pub apps: [TextAppClient; 2],
    pub app_surfaces: [WlSurface; 2],
    pub focused_app: Option<usize>,
    pub ime: Option<ImeWireClient>,
    pub vkb: Option<VkbWireClient>,
    pub physical_held: BTreeSet<u32>,
    pub paused_while_locked_with_held_keys: bool,
    pub saw_duplicate_physical_mod_press: bool,
    pub vkb_keymap_only_while_locked: bool,
    pub time_ms: u32,
    pub err: Option<Failure>,
}

impl ImeVkbApp {
    pub fn open() -> Result<Self, Failure> {
        let mut comp = IsolatedCompositor::new(
            "kylver-tear-ime-vkb",
            Size::new(OUTPUT_W, OUTPUT_H),
            Some("[keyboard]\nlayout = \"us,de\"\n"),
        )?;
        let (app0, surf0) = connect_text_window(&mut comp, Rect::new(40.0, 40.0, 560.0, 420.0))?;
        let (app1, surf1) = connect_text_window(&mut comp, Rect::new(640.0, 80.0, 560.0, 420.0))?;
        let mut app = Self {
            comp,
            apps: [app0, app1],
            app_surfaces: [surf0, surf1],
            focused_app: None,
            ime: None,
            vkb: None,
            physical_held: BTreeSet::new(),
            paused_while_locked_with_held_keys: false,
            saw_duplicate_physical_mod_press: false,
            vkb_keymap_only_while_locked: false,
            time_ms: 100,
            err: None,
        };
        app.focus_app(Some(0));
        Ok(app)
    }

    pub fn step(&mut self, action: ImeVkbAction) {
        self.err = None;
        self.time_ms = self.time_ms.wrapping_add(16);
        self.dispatch_action(action);
        self.pump_all();
        if self.err.is_none() {
            self.err = check_step_invariants(self);
        }
    }

    fn dispatch_action(&mut self, action: ImeVkbAction) {
        match action {
            ImeVkbAction::FocusApp(target) => self.focus_app(target.map(usize::from)),
            ImeVkbAction::TextInputEnable { app } => self.text_input_enable(usize::from(app)),
            ImeVkbAction::TextInputDisable { app } => self.text_input_disable(usize::from(app)),
            ImeVkbAction::TextInputUpdate {
                app,
                surrounding,
                cursor_x,
                cursor_y,
                cursor_w,
                cursor_h,
                hint_password,
            } => self.text_input_update(&TextUpdateSpec {
                app_idx: usize::from(app),
                surrounding: &surrounding,
                cursor: (cursor_x, cursor_y, cursor_w, cursor_h),
                hint_password,
            }),
            ImeVkbAction::TextInputCommit { app } => self.text_input_commit(usize::from(app)),
            ImeVkbAction::ImeConnect => self.ime_connect(),
            ImeVkbAction::ImeDisconnect => self.ime_disconnect(),
            ImeVkbAction::ImeDuplicateAttempt => self.ime_duplicate_attempt(),
            ImeVkbAction::ImeGrabKeyboard => self.ime_grab_keyboard(),
            ImeVkbAction::ImeReleaseKeyboardGrab => self.ime_release_grab(),
            ImeVkbAction::ImeCreatePopup { width, height } => {
                self.ime_create_popup((width, height))
            }
            ImeVkbAction::ImeDestroyPopup => self.ime_destroy_popup(),
            ImeVkbAction::ImeCommitComposition {
                preedit,
                commit,
                delete_before,
                delete_after,
            } => self.ime_commit(&CompositionSpec {
                preedit: preedit.as_deref(),
                commit: commit.as_deref(),
                delete_before,
                delete_after,
            }),
            ImeVkbAction::ImeEchoKey { key, pressed } => self.ime_echo_key(key, pressed),
            ImeVkbAction::VkbConnect => self.vkb_connect(),
            ImeVkbAction::VkbUploadKeymap { kind } => self.vkb_upload_keymap(kind),
            ImeVkbAction::VkbKey { key, pressed } => self.vkb_key(key, pressed),
            ImeVkbAction::VkbModifiers {
                depressed,
                latched,
                locked,
                group,
            } => self.vkb_modifiers(VkbModMask {
                depressed,
                latched,
                locked,
                group,
            }),
            ImeVkbAction::VkbDestroy => self.vkb_destroy(),
            ImeVkbAction::VkbDisconnect => self.vkb_disconnect(),
            ImeVkbAction::PhysicalKey { key, pressed } => self.physical_key(key, pressed),
            ImeVkbAction::SwitchLayout { delta } => self.switch_layout(delta),
            ImeVkbAction::ResetPausedKeys => self.reset_paused_keys(),
            ImeVkbAction::ToggleSessionLock => self.toggle_session_lock(),
            ImeVkbAction::ProbeVkbNoKeymapError => self.probe_vkb_no_keymap_error(),
            ImeVkbAction::TeardownAllAndVerifyClean => self.teardown_all_and_verify_clean(),
        }
    }

    pub fn snapshot(&self) -> ImeVkbSnap {
        ImeVkbSnap {
            focused_app: self.focused_app.map(|i| i as u8),
            has_ime: self.comp.state.ime.has_input_method(),
            has_grab: has_ime_keyboard_grab(&self.comp.state),
            visible_popups: self.comp.state.ime.visible_popups().len(),
            vk_count: self.comp.state.virtual_keyboards.active_count(),
            physical_held: self.physical_held.len(),
            seat_pressed: self.comp.state.keyboard.pressed_keys().len(),
            active_layout: self.comp.state.xkb_runtime.active_layout_index(),
            locked: self.comp.state.core.is_locked(),
        }
    }

    fn pump_all(&mut self) {
        self.comp.dispatch();
        self.apps[0].pump(&mut self.comp);
        self.apps[1].pump(&mut self.comp);
        if let Some(ime) = self.ime.as_mut() {
            ime.drain(&mut self.comp);
        }
        if let Some(vkb) = self.vkb.as_mut() {
            vkb.drain(&mut self.comp);
        }
    }

    fn focus_app(&mut self, target: Option<usize>) {
        self.focused_app = target.filter(|&idx| idx < 2);
        let focus = self
            .focused_app
            .map(|idx| FocusTarget::Wayland(self.app_surfaces[idx].clone()));
        let kbd = self.comp.state.keyboard.clone();
        kbd.set_focus(&mut self.comp.state, focus, SERIAL_COUNTER.next_serial());
        self.pump_all();
    }

    fn text_input_enable(&mut self, app_idx: usize) {
        if app_idx < 2 {
            self.apps[app_idx].text_input.enable();
        }
    }

    fn text_input_disable(&mut self, app_idx: usize) {
        if app_idx < 2 {
            self.apps[app_idx].text_input.disable();
        }
    }

    fn text_input_update(&mut self, spec: &TextUpdateSpec<'_>) {
        if spec.app_idx >= 2 {
            return;
        }
        let ti = &self.apps[spec.app_idx].text_input;
        let len = i32::try_from(spec.surrounding.len()).unwrap_or(0);
        ti.set_surrounding_text(spec.surrounding.to_owned(), len, len);
        ti.set_text_change_cause(ChangeCause::InputMethod);
        ti.set_cursor_rectangle(spec.cursor.0, spec.cursor.1, spec.cursor.2, spec.cursor.3);
        let purpose = if spec.hint_password {
            ContentPurpose::Password
        } else {
            ContentPurpose::Normal
        };
        ti.set_content_type(ContentHint::None, purpose);
    }

    fn text_input_commit(&mut self, app_idx: usize) {
        if app_idx < 2 {
            self.apps[app_idx].commit_serial = self.apps[app_idx].commit_serial.wrapping_add(1);
            self.apps[app_idx].text_input.commit();
        }
    }

    fn ime_connect(&mut self) {
        if self.ime.is_none() {
            self.ime = Some(ImeWireClient::connect(&mut self.comp, true));
        }
    }

    fn ime_disconnect(&mut self) {
        self.ime = None;
        self.comp.dispatch();
        self.pump_all();
    }

    fn ime_duplicate_attempt(&mut self) {
        if self.ime.is_none() {
            self.ime_connect();
        }
        let mut dup = ImeWireClient::connect(&mut self.comp, false);
        dup.drain(&mut self.comp);
        if !dup.unavailable {
            self.err = Some(Failure::assert(
                "duplicate-ime-unavailable",
                "second zwp_input_method_v2 binding did not receive unavailable event",
            ));
            return;
        }
        if let Some(primary) = self.ime.as_mut() {
            primary.drain(&mut self.comp);
            if primary.unavailable {
                self.err = Some(Failure::assert(
                    "primary-ime-preserved",
                    "primary active IME wrongly received unavailable when duplicate attempted bind",
                ));
            }
        }
    }

    fn ime_grab_keyboard(&mut self) {
        if let Some(ime) = self.ime.as_mut() {
            ime.grab_keyboard(&mut self.comp);
        }
    }

    fn ime_release_grab(&mut self) {
        if let Some(ime) = self.ime.as_mut() {
            ime.release_keyboard_grab(&mut self.comp);
        }
    }

    fn ime_create_popup(&mut self, size: (u32, u32)) {
        if let Some(ime) = self.ime.as_mut() {
            ime.create_popup(&mut self.comp, size);
        }
    }

    fn ime_destroy_popup(&mut self) {
        if let Some(ime) = self.ime.as_mut() {
            ime.destroy_popup(&mut self.comp);
        }
    }

    fn ime_commit(&mut self, spec: &CompositionSpec<'_>) {
        if let Some(ime) = self.ime.as_mut() {
            ime.commit_composition(&mut self.comp, spec);
        }
    }

    fn ime_echo_key(&mut self, key: u32, down: bool) {
        let time = self.time_ms;
        if let Some(ime) = self.ime.as_mut() {
            ime.send_vk_key(&mut self.comp, KeyPressArgs { time, key, down });
        }
    }

    fn vkb_connect(&mut self) {
        if self.vkb.is_none() {
            self.vkb_keymap_only_while_locked = false;
            self.vkb = Some(VkbWireClient::connect(&mut self.comp));
        }
    }

    fn vkb_upload_keymap(&mut self, kind: KeymapKind) {
        let Some(vkb) = self.vkb.as_mut() else {
            return;
        };
        let was_uploaded = vkb.keymap_uploaded;
        let layout = match kind {
            KeymapKind::Us => "us",
            KeymapKind::De => "de",
        };
        vkb.upload_keymap(&mut self.comp, layout);
        if self.comp.state.core.is_locked() {
            if !was_uploaded {
                self.vkb_keymap_only_while_locked = true;
            }
        } else {
            self.vkb_keymap_only_while_locked = false;
        }
    }

    fn vkb_key(&mut self, key: u32, down: bool) {
        let time = self.time_ms;
        let Some(vkb) = self.vkb.as_mut() else {
            return;
        };
        if vkb.keymap_uploaded {
            vkb.send_key(&mut self.comp, KeyPressArgs { time, key, down });
        }
    }

    fn vkb_modifiers(&mut self, mask: VkbModMask) {
        let Some(vkb) = self.vkb.as_mut() else {
            return;
        };
        if vkb.keymap_uploaded {
            vkb.send_modifiers(&mut self.comp, mask);
        }
    }

    fn vkb_destroy(&mut self) {
        if let Some(vkb) = self.vkb.as_mut() {
            vkb.destroy(&mut self.comp);
        }
        self.vkb = None;
        self.vkb_keymap_only_while_locked = false;
        self.comp.dispatch();
    }

    fn vkb_disconnect(&mut self) {
        self.vkb = None;
        self.vkb_keymap_only_while_locked = false;
        self.comp.dispatch();
    }

    fn physical_key(&mut self, evdev_key: u32, pressed: bool) {
        let keycode = Keycode::new(evdev_key.saturating_add(8));
        let key_state = if pressed {
            let was_held = !self.physical_held.insert(evdev_key);
            if was_held && is_modifier_evdev(evdev_key) {
                self.saw_duplicate_physical_mod_press = true;
            }
            KeyState::Pressed
        } else {
            self.physical_held.remove(&evdev_key);
            KeyState::Released
        };
        self.comp
            .state
            .handle_key_event(keycode, key_state, self.time_ms);
    }

    fn switch_layout(&mut self, delta: i32) {
        let kbd = self.comp.state.keyboard.clone();
        let mut xkb = std::mem::take(&mut self.comp.state.xkb_runtime);
        let _ = xkb.cycle_layout(&mut self.comp.state, &kbd, delta);
        self.comp.state.xkb_runtime = xkb;
    }

    fn reset_paused_keys(&mut self) {
        if self.comp.state.core.is_locked() && !self.physical_held.is_empty() {
            self.paused_while_locked_with_held_keys = true;
        }
        let kbd = self.comp.state.keyboard.clone();
        let mut xkb = std::mem::take(&mut self.comp.state.xkb_runtime);
        let _ = xkb.reset_pressed_keys_for_pause(
            &mut self.comp.state,
            &kbd,
            SERIAL_COUNTER.next_serial(),
            self.time_ms,
        );
        self.comp.state.xkb_runtime = xkb;
        self.physical_held.clear();
    }

    fn probe_vkb_no_keymap_error(&mut self) {
        if self.comp.state.core.is_locked() {
            return;
        }
        let mut probe = VkbWireClient::connect(&mut self.comp);
        let args = KeyPressArgs {
            time: self.time_ms,
            key: 30,
            down: true,
        };
        probe.send_key(&mut self.comp, args);
        if probe.display_errors.is_empty() {
            self.err = Some(Failure::assert(
                "vkb-key-before-keymap-posts-error",
                "virtual keyboard key before keymap did not trigger wl_display.error(NoKeymap)",
            ));
        }
    }

    fn toggle_session_lock(&mut self) {
        if self.comp.state.core.is_locked() {
            self.comp.state.dispatch(Action::SessionUnlocked);
            self.focus_app(self.focused_app);
        } else {
            self.comp.state.dispatch(Action::LockSession);
            kylver_compositor::ime::clear_ime_for_session_lock(&mut self.comp.state);
        }
    }

    fn teardown_all_and_verify_clean(&mut self) {
        if self.comp.state.core.is_locked() {
            self.comp.state.dispatch(Action::SessionUnlocked);
            self.focus_app(self.focused_app);
        }
        let held: Vec<u32> = self.physical_held.iter().copied().collect();
        for evdev in held {
            self.physical_key(evdev, false);
        }
        self.ime = None;
        self.vkb = None;
        self.comp.dispatch();
        self.pump_all();
        self.err = verify_clean_keyboard_state(self);
    }
}

const fn is_modifier_evdev(evdev: u32) -> bool {
    matches!(evdev, 29 | 42 | 54 | 56 | 97 | 100 | 125 | 126)
}

fn connect_text_window(
    comp: &mut IsolatedCompositor,
    floating_rect: Rect,
) -> Result<(TextAppClient, WlSurface), Failure> {
    let existing: BTreeSet<WindowId> = comp.state.windows.keys().copied().collect();
    let app = TextAppClient::connect_and_map(comp, (560, 420));
    let win_id = comp
        .state
        .windows
        .keys()
        .copied()
        .find(|id| !existing.contains(id))
        .ok_or_else(|| Failure::assert("window-map", "mapped text app window missing"))?;
    comp.state.dispatch(Action::SetFloatingRect {
        id: win_id,
        rect: floating_rect,
    });
    comp.settle_animations();
    let surface = comp
        .state
        .windows
        .get(&win_id)
        .and_then(ManagedWindow::wl_surface)
        .ok_or_else(|| Failure::assert("window-surface", "mapped window missing wl_surface"))?;
    Ok((app, surface))
}
