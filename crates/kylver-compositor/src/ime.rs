//! Server-side Wayland Input Method Editor (IME) stack implementing `zwp_text_input_v3`,
//! `zwp_input_method_v2`, and `zwp_virtual_keyboard_manager_v1`.
//!
//! # Security & Lock-Screen Isolation
//! - `zwp_text_input_manager_v3` is advertised to **all** Wayland clients (including sandboxed
//!   Flatpak/container apps accepted via `wp_security_context_v1`) so sandboxed apps can compose
//!   CJK and dead-key input natively.
//! - `zwp_input_method_manager_v2` and `zwp_virtual_keyboard_manager_v1` are strictly gated with
//!   [`can_view_privileged_desktop`] so sandboxed clients and XWayland cannot bind privileged IME
//!   keylogging or synthetic key-injection globals.
//! - While [`kylver_core::CompositorState::is_locked`] is `true`, keystrokes NEVER reach
//!   [`InputMethodKeyboardGrab`], `zwp_text_input_v3` focus is cleared and never attached to
//!   [`FocusTarget::LockSurface`], IME popups are suppressed/cleared, and `zwp_virtual_keyboard_v1`
//!   key and modifier injections are dropped at protocol dispatch time.

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
};

use kylver_core::OutputId;
use smithay::{
    backend::input::{KeyState, Keycode},
    desktop::{PopupKind, PopupManager, find_popup_root_surface},
    input::keyboard::{
        FilterResult, KeyboardHandle, KeyboardTarget, Keysym, KeysymHandle, ModifiersState, xkb,
    },
    reexports::{
        wayland_protocols::wp::text_input::zv3::server::{
            zwp_text_input_manager_v3::ZwpTextInputManagerV3,
            zwp_text_input_v3::{self, ZwpTextInputV3},
        },
        wayland_protocols_misc::zwp_input_method_v2::server::{
            zwp_input_method_keyboard_grab_v2::{self, ZwpInputMethodKeyboardGrabV2},
            zwp_input_method_manager_v2::{self, ZwpInputMethodManagerV2},
            zwp_input_method_v2::{self, ZwpInputMethodV2},
            zwp_input_popup_surface_v2::{self, ZwpInputPopupSurfaceV2},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, Resource,
            backend::{ClientId, ObjectId},
            delegate_dispatch, delegate_global_dispatch,
            protocol::{wl_keyboard::KeyState as WlKeyState, wl_surface::WlSurface},
        },
    },
    utils::{Logical, Point, Rectangle, Serial, Size},
    wayland::{
        compositor::{SubsurfaceCachedState, get_parent, with_states},
        input_method::{
            InputMethodHandler, InputMethodKeyboardGrab, InputMethodKeyboardUserData,
            InputMethodManagerGlobalData, InputMethodManagerState, InputMethodPopupSurfaceUserData,
            InputMethodUserData, PopupSurface,
        },
        seat::WaylandFocus,
        text_input::{TextInputManagerState, TextInputSeat, TextInputUserData},
    },
};
use tracing::debug;

use crate::{
    focus::FocusTarget,
    security_context::can_view_privileged_desktop,
    state::{
        KylverState, resolve_committed_surface_size, vt_switch_target, window_geometry_offset,
    },
    virtual_keyboard::VirtualKeyboardManagerState,
};

/// Logical pixel gap placed between the text caret rectangle and the IME candidate popup.
pub const IME_POPUP_CARET_GAP_PX: i32 = 4;

/// Maximum number of concurrently tracked `zwp_input_popup_surface_v2` surfaces.
pub const MAX_IME_POPUPS: usize = 16;

/// Bounded traversal depth for subsurface parent chains when resolving IME parent geometry.
pub const MAX_SURFACE_PARENT_DEPTH: usize = 32;

/// Server-side Smithay protocol manager handles for the Wayland IME stack.
#[derive(Debug)]
pub struct ImeManagerStates {
    /// `zwp_text_input_manager_v3` global (visible to all clients, including sandboxes).
    pub text_input_manager: TextInputManagerState,
    /// `zwp_input_method_manager_v2` global (gated by [`can_view_privileged_desktop`]).
    pub input_method_manager: InputMethodManagerState,
    /// `zwp_virtual_keyboard_manager_v1` global (gated by [`can_view_privileged_desktop`]).
    pub virtual_keyboard_manager: VirtualKeyboardManagerState,
}

impl ImeManagerStates {
    /// Registers `zwp_text_input_manager_v3` (unfiltered), `zwp_input_method_manager_v2`
    /// (privileged-only), and `zwp_virtual_keyboard_manager_v1` (privileged-only) on `display`.
    #[must_use]
    pub fn register(display: &DisplayHandle) -> Self {
        let text_input_manager = TextInputManagerState::new::<KylverState>(display);
        let input_method_manager =
            InputMethodManagerState::new::<KylverState, _>(display, can_view_privileged_desktop);
        let virtual_keyboard_manager = VirtualKeyboardManagerState::new::<KylverState, _>(
            display,
            can_view_privileged_desktop,
        );
        Self {
            text_input_manager,
            input_method_manager,
            virtual_keyboard_manager,
        }
    }
}

/// Active `zwp_input_popup_surface_v2` candidate window tracked for compositing and layout.
#[derive(Debug, Clone)]
pub struct ImePopupEntry {
    /// Underlying Smithay IME popup surface handle.
    pub surface: PopupSurface,
    /// Computed output-local logical top-left origin clamped within the target output bounds.
    pub origin: Point<i32, Logical>,
    /// Compositor output on which the popup's parent surface resides.
    pub output_id: OutputId,
}

/// RAII re-entrancy guard incrementing and decrementing `virtual_keyboard_dispatch_depth` around
/// `zwp_virtual_keyboard_v1` dispatch so depth can never leak on early returns or panics.
#[derive(Debug)]
pub struct VirtualKeyboardDispatchGuard {
    depth: Arc<AtomicU32>,
}

impl Drop for VirtualKeyboardDispatchGuard {
    fn drop(&mut self) {
        let _ = self
            .depth
            .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                Some(current.saturating_sub(1))
            });
    }
}

/// Per-`zwp_text_input_v3` client instance commit-serial and enable-state tracking so Kylver can
/// emit protocol-mandated `zwp_text_input_v3.done(serial)` replies after client `commit` requests
/// without diverging from Smithay 0.7's internal serial counter.
#[derive(Debug, Default, Clone, Copy)]
struct TextInputInstanceState {
    /// Total `zwp_text_input_v3.commit` requests received on this object (mirrors Smithay's
    /// internal `Instance::serial`, wrapping on overflow).
    serial: u32,
    /// Staged `enable` (`Some(true)`) or `disable` (`Some(false)`) awaiting `commit`.
    pending_enable: Option<bool>,
    /// Whether this `zwp_text_input_v3` instance is currently enabled.
    enabled: bool,
}

/// Active preedit string last committed by `zwp_input_method_v2`, preserved across client-side
/// `zwp_text_input_v3.commit` acknowledgements so sending `done(serial)` never wipes live CJK
/// composition text.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ActivePreedit {
    text: String,
    cursor_begin: i32,
    cursor_end: i32,
}

/// Maximum number of simultaneously held physical keys tracked while forwarded to an active
/// `zwp_input_method_keyboard_grab_v2`.
const MAX_TRACKED_IME_GRABBED_KEYS: usize = 64;

/// Snapshot of a physically pressed key forwarded to an active `zwp_input_method_keyboard_grab_v2`.
///
/// Captures the XKB keysyms and modifier state computed during the physical press so when the IME
/// daemon echoes the unconsumed key back via `zwp_virtual_keyboard_v1`, the compositor can
/// evaluate compositor keybinds and deliver the key to the focused client without feeding a
/// duplicate `xkb_state_update_key` into `state.keyboard`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ImeGrabbedKey {
    pub(crate) keycode: Keycode,
    pub(crate) modifiers: ModifiersState,
    pub(crate) mod_sym: Keysym,
    pub(crate) raw_sym: Keysym,
    pub(crate) latin_sym: Option<Keysym>,
    pub(crate) mods_changed: bool,
}

/// Compositor-side runtime state for the Wayland IME stack (`zwp_text_input_v3`,
/// `zwp_input_method_v2`, and `zwp_virtual_keyboard_manager_v1`).
#[derive(Debug, Default)]
pub struct ImeState {
    /// Registered Wayland manager globals (present once attached to a [`DisplayHandle`]).
    managers: Option<ImeManagerStates>,
    /// Active IME candidate popup surfaces in insertion/update order (bounded by [`MAX_IME_POPUPS`]).
    popups: Vec<ImePopupEntry>,
    /// Most recent committed caret rectangle from `zwp_text_input_v3::set_cursor_rectangle`.
    last_cursor_rectangle: Option<Rectangle<i32, Logical>>,
    /// Uncommitted caret rectangle staged before `zwp_text_input_v3::commit`.
    pending_cursor_rectangle: Option<Rectangle<i32, Logical>>,
    /// Re-entrancy depth counter preventing `zwp_virtual_keyboard_v1` synthetic keys from feeding
    /// back into [`InputMethodKeyboardGrab`].
    virtual_keyboard_dispatch_depth: Arc<AtomicU32>,
    /// Number of currently bound live `zwp_input_method_v2` daemon instances.
    active_input_method_count: usize,
    /// Wayland client ID of the active `zwp_input_method_v2` daemon, if connected.
    active_input_method_client: Option<ClientId>,
    /// Physically held keys that were forwarded to the active `zwp_input_method_keyboard_grab_v2`
    /// rather than directly to the focused client.
    grabbed_physical_keys: Vec<ImeGrabbedKey>,
    /// Object ID of the last `wl_surface` synced into `zwp_text_input_v3` focus so stale cursor
    /// rectangles are cleared even when Smithay's `WlSurface::enter` updated `TextInputHandle`
    /// before `SeatHandler::focus_changed` ran.
    last_focused_surface: Option<ObjectId>,
    /// Per-instance serial & enable state keyed by `ZwpTextInputV3` object ID.
    text_input_instances: HashMap<ObjectId, TextInputInstanceState>,
    /// Currently active `ZwpTextInputV3` object ID for the focused surface (mirrors Smithay's
    /// `active_text_input_id`, including when no `zwp_input_method_v2` daemon is connected).
    active_text_input_id: Option<ObjectId>,
    /// Uncommitted preedit string staged by `zwp_input_method_v2::set_preedit_string` awaiting
    /// `zwp_input_method_v2::commit`.
    pending_im_preedit: Option<ActivePreedit>,
    /// Most recently committed preedit string currently displayed by the active client.
    active_im_preedit: Option<ActivePreedit>,
    /// Whether `zwp_input_method_v2` has staged uncommitted text events (`commit_string`,
    /// `set_preedit_string`, or `delete_surrounding_text`) awaiting `zwp_input_method_v2::commit`.
    im_has_pending_events: bool,
}

impl ImeState {
    /// Creates an empty [`ImeState`] without registering Wayland globals (useful in pure unit
    /// tests).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an [`ImeState`] and registers all three IME Wayland globals on `display` with
    /// fail-closed sandbox gating for privileged protocols.
    #[must_use]
    pub fn new_with_globals(display: &DisplayHandle) -> Self {
        Self {
            managers: Some(ImeManagerStates::register(display)),
            ..Self::default()
        }
    }

    /// Returns references to the registered Wayland IME manager globals, if initialized.
    #[must_use]
    pub const fn managers(&self) -> Option<&ImeManagerStates> {
        self.managers.as_ref()
    }

    /// Returns `true` when at least one `zwp_input_method_v2` daemon instance is currently bound.
    #[must_use]
    pub const fn has_input_method(&self) -> bool {
        self.active_input_method_count > 0
    }

    /// Returns the Wayland [`ClientId`] of the currently active `zwp_input_method_v2` daemon.
    #[must_use]
    pub(crate) const fn input_method_client_id(&self) -> Option<&ClientId> {
        self.active_input_method_client.as_ref()
    }

    /// Records a physically pressed key that was forwarded to the active IME keyboard grab.
    pub(crate) fn record_grabbed_physical_key(&mut self, entry: ImeGrabbedKey) {
        if let Some(existing) = self
            .grabbed_physical_keys
            .iter_mut()
            .find(|k| k.keycode == entry.keycode)
        {
            *existing = entry;
            return;
        }
        if self.grabbed_physical_keys.len() >= MAX_TRACKED_IME_GRABBED_KEYS {
            self.grabbed_physical_keys.remove(0);
        }
        self.grabbed_physical_keys.push(entry);
    }

    /// Looks up a physically held key that was forwarded to the active IME keyboard grab.
    #[must_use]
    pub(crate) fn grabbed_physical_key(&self, keycode: Keycode) -> Option<ImeGrabbedKey> {
        self.grabbed_physical_keys
            .iter()
            .find(|k| k.keycode == keycode)
            .copied()
    }

    /// Removes `keycode` from the tracked IME-grabbed physical key set on physical key release.
    pub(crate) fn remove_grabbed_physical_key(&mut self, keycode: Keycode) {
        self.grabbed_physical_keys.retain(|k| k.keycode != keycode);
    }

    /// Clears all tracked IME-grabbed physical keys (called when the IME keyboard grab ends).
    pub(crate) fn clear_grabbed_physical_keys(&mut self) {
        self.grabbed_physical_keys.clear();
    }

    /// Returns all tracked IME popup entries (including any not yet pruned).
    #[must_use]
    pub fn popups(&self) -> &[ImePopupEntry] {
        &self.popups
    }

    /// Returns all currently alive IME popup entries ready for scene compositing.
    #[must_use]
    pub fn visible_popups(&self) -> Vec<&ImePopupEntry> {
        self.popups
            .iter()
            .filter(|entry| entry.surface.alive())
            .collect()
    }

    /// Returns all currently alive IME popup entries anchored on `output_id`.
    #[must_use]
    pub fn visible_popups_for_output(&self, output_id: OutputId) -> Vec<&ImePopupEntry> {
        self.popups
            .iter()
            .filter(|entry| entry.output_id == output_id && entry.surface.alive())
            .collect()
    }

    /// Returns `true` when at least one alive IME popup surface is currently visible.
    #[must_use]
    pub fn has_visible_popups(&self) -> bool {
        self.popups.iter().any(|entry| entry.surface.alive())
    }

    /// Returns `true` if `surface` belongs to a currently tracked IME popup.
    #[must_use]
    pub fn is_ime_popup_surface(&self, surface: &WlSurface) -> bool {
        let target_id = surface.id();
        self.popups
            .iter()
            .any(|entry| entry.surface.wl_surface().id() == target_id)
    }

    /// Returns the most recently committed `zwp_text_input_v3` cursor rectangle, if any.
    #[must_use]
    pub const fn last_cursor_rectangle(&self) -> Option<Rectangle<i32, Logical>> {
        self.last_cursor_rectangle
    }

    /// Updates the cached committed cursor rectangle.
    pub fn set_last_cursor_rectangle(&mut self, rect: Option<Rectangle<i32, Logical>>) {
        self.last_cursor_rectangle = rect;
    }

    /// Returns the current nested `zwp_virtual_keyboard_v1` dispatch depth.
    #[must_use]
    pub fn virtual_keyboard_dispatch_depth(&self) -> u32 {
        self.virtual_keyboard_dispatch_depth.load(Ordering::Acquire)
    }

    /// Returns `true` while executing inside a `zwp_virtual_keyboard_v1` dispatch frame.
    #[must_use]
    pub fn is_virtual_keyboard_dispatching(&self) -> bool {
        self.virtual_keyboard_dispatch_depth() > 0
    }

    /// Enters a `zwp_virtual_keyboard_v1` dispatch scope, returning an RAII guard that decrements
    /// the depth counter automatically on drop.
    #[must_use]
    pub fn enter_virtual_keyboard_dispatch(&self) -> VirtualKeyboardDispatchGuard {
        let _ = self.virtual_keyboard_dispatch_depth.try_update(
            Ordering::AcqRel,
            Ordering::Acquire,
            |current| Some(current.saturating_add(1)),
        );
        VirtualKeyboardDispatchGuard {
            depth: Arc::clone(&self.virtual_keyboard_dispatch_depth),
        }
    }

    /// Inserts or updates a tracked IME popup entry, deduplicating by surface ID and bounding the
    /// popup list to [`MAX_IME_POPUPS`].
    pub fn upsert_popup(
        &mut self,
        surface: PopupSurface,
        origin: Point<i32, Logical>,
        output_id: OutputId,
    ) {
        self.prune_dead_popups();
        let surface_id = surface.wl_surface().id();
        if let Some(existing) = self
            .popups
            .iter_mut()
            .find(|entry| entry.surface.wl_surface().id() == surface_id)
        {
            existing.surface = surface;
            existing.origin = origin;
            existing.output_id = output_id;
            return;
        }
        while self.popups.len() >= MAX_IME_POPUPS {
            self.popups.remove(0);
        }
        self.popups.push(ImePopupEntry {
            surface,
            origin,
            output_id,
        });
    }

    /// Removes a tracked IME popup matching `surface`, returning `true` if an entry was removed.
    pub fn remove_popup(&mut self, surface: &PopupSurface) -> bool {
        let before = self.popups.len();
        let target_id = surface.wl_surface().id();
        self.popups.retain(|entry| {
            entry.surface != *surface && entry.surface.wl_surface().id() != target_id
        });
        self.popups.len() != before
    }

    /// Drops any tracked IME popups whose underlying Wayland resources are no longer alive.
    /// Returns `true` if at least one dead popup was removed.
    pub fn prune_dead_popups(&mut self) -> bool {
        let before = self.popups.len();
        self.popups.retain(|entry| entry.surface.alive());
        self.popups.len() != before
    }

    /// Clears all tracked IME popups, returning `true` if the list was previously non-empty.
    pub fn clear_popups(&mut self) -> bool {
        if self.popups.is_empty() {
            return false;
        }
        self.popups.clear();
        true
    }

    /// Resets active text-input enablement and live preedit tracking (e.g. on focus change,
    /// session lock, or IME attach/detach) while preserving each `zwp_text_input_v3` object's
    /// lifetime commit serial counter.
    fn reset_active_text_input_state(&mut self) {
        self.active_text_input_id = None;
        self.pending_im_preedit = None;
        self.active_im_preedit = None;
        self.im_has_pending_events = false;
        for inst in self.text_input_instances.values_mut() {
            inst.pending_enable = None;
            inst.enabled = false;
        }
    }

    /// Removes per-instance tracking for a destroyed `zwp_text_input_v3` object and clears active
    /// text-input/preedit state if it was the active instance.
    fn remove_text_input_instance(&mut self, resource_id: &ObjectId) {
        self.text_input_instances.remove(resource_id);
        if self.active_text_input_id.as_ref() == Some(resource_id) {
            self.active_text_input_id = None;
            self.pending_im_preedit = None;
            self.active_im_preedit = None;
            self.im_has_pending_events = false;
        }
    }
}

/// Computes the clamped output-local logical top-left origin for an IME candidate popup.
///
/// Anchors below the caret at
/// `(parent_rect.loc.x + cursor_rect.loc.x, parent_rect.loc.y + cursor_rect.loc.y + cursor_rect.size.h + 4)`.
/// If placing the popup below the caret would overflow the bottom edge of `output_size`, flips
/// above the caret to `(parent_rect.loc.y + cursor_rect.loc.y - popup_size.h - 4).max(0)`.
/// Clamps `x` to `[0, (output_size.w - popup_size.w).max(0)]` and `y` to
/// `[0, (output_size.h - popup_size.h).max(0)]`.
#[must_use]
pub fn compute_ime_popup_position(
    parent_rect: Rectangle<i32, Logical>,
    cursor_rect: Rectangle<i32, Logical>,
    popup_size: Size<i32, Logical>,
    output_size: Size<i32, Logical>,
) -> Point<i32, Logical> {
    let popup_w = popup_size.w.max(0);
    let popup_h = popup_size.h.max(0);
    let out_w = output_size.w.max(0);
    let out_h = output_size.h.max(0);

    let caret_x = parent_rect.loc.x.saturating_add(cursor_rect.loc.x);
    let caret_y = parent_rect.loc.y.saturating_add(cursor_rect.loc.y);
    let caret_h = cursor_rect.size.h.max(0);

    let below_y = caret_y
        .saturating_add(caret_h)
        .saturating_add(IME_POPUP_CARET_GAP_PX);
    let raw_y = if below_y.saturating_add(popup_h) > out_h {
        caret_y
            .saturating_sub(popup_h)
            .saturating_sub(IME_POPUP_CARET_GAP_PX)
            .max(0)
    } else {
        below_y
    };

    let max_x = out_w.saturating_sub(popup_w).max(0);
    let max_y = out_h.saturating_sub(popup_h).max(0);
    let clamped_x = caret_x.clamp(0, max_x);
    let clamped_y = raw_y.clamp(0, max_y);

    Point::from((clamped_x, clamped_y))
}

/// Returns `true` when a hardware key event MUST bypass an active `zwp_input_method_v2` keyboard
/// grab and run through compositor/lock-screen handling instead.
///
/// Guarantees that:
/// - Lock-screen input (`session_locked == true`) NEVER reaches any IME daemon.
/// - Linux VT switch chords (`Ctrl+Alt+F1..F12` and `XF86_Switch_VT_1..=12`) ALWAYS execute.
/// - Global overview navigation (`overview_active == true`) ALWAYS executes.
/// - Drag-and-drop cancellation (`dnd_active && keysym == Escape`) ALWAYS executes.
/// - Hardware audio, MPRIS2 media transport, display/keyboard brightness, lock, and power/sleep
///   keys (`XF86Audio*`, `XF86MonBrightness*`, `XF86KbdBrightness*`, `XF86ScreenSaver`,
///   `XF86PowerOff`/`Sleep`/`Suspend`/`Hibernate`) ALWAYS bypass IME grabs.
/// - Compositor `Super` (`Logo`) chords and `Alt+Tab` / `Alt+Shift+Tab` ALWAYS execute.
#[must_use]
pub const fn should_bypass_ime_grab(
    modifiers: &ModifiersState,
    keysym: Keysym,
    overview_active: bool,
    dnd_active: bool,
    session_locked: bool,
) -> bool {
    if session_locked || overview_active {
        return true;
    }

    let raw = keysym.raw();
    if vt_switch_target(raw).is_some() {
        return true;
    }
    if modifiers.ctrl
        && modifiers.alt
        && raw >= xkb::keysyms::KEY_F1
        && raw <= xkb::keysyms::KEY_F12
    {
        return true;
    }
    if dnd_active && raw == xkb::keysyms::KEY_Escape {
        return true;
    }
    if modifiers.logo {
        return true;
    }
    if matches!(
        raw,
        xkb::keysyms::KEY_Print
            | xkb::keysyms::KEY_XF86AudioRaiseVolume
            | xkb::keysyms::KEY_XF86AudioLowerVolume
            | xkb::keysyms::KEY_XF86AudioMute
            | xkb::keysyms::KEY_XF86AudioMicMute
            | xkb::keysyms::KEY_XF86AudioPlay
            | xkb::keysyms::KEY_XF86AudioPause
            | xkb::keysyms::KEY_XF86AudioNext
            | xkb::keysyms::KEY_XF86AudioPrev
            | xkb::keysyms::KEY_XF86AudioStop
            | xkb::keysyms::KEY_XF86MonBrightnessUp
            | xkb::keysyms::KEY_XF86MonBrightnessDown
            | xkb::keysyms::KEY_XF86KbdBrightnessUp
            | xkb::keysyms::KEY_XF86KbdBrightnessDown
            | xkb::keysyms::KEY_XF86ScreenSaver
            | xkb::keysyms::KEY_XF86PowerOff
            | xkb::keysyms::KEY_XF86Sleep
            | xkb::keysyms::KEY_XF86Suspend
            | xkb::keysyms::KEY_XF86Hibernate
    ) {
        return true;
    }
    if modifiers.alt && (raw == xkb::keysyms::KEY_Tab || raw == xkb::keysyms::KEY_ISO_Left_Tab) {
        return true;
    }

    false
}

/// Returns `true` when `keyboard` currently has a Smithay [`InputMethodKeyboardGrab`] installed.
#[must_use]
pub fn is_ime_keyboard_grab(keyboard: &KeyboardHandle<KylverState>) -> bool {
    keyboard
        .with_grab(|_, grab| grab.downcast_ref::<InputMethodKeyboardGrab>().is_some())
        .unwrap_or(false)
}

/// Returns `true` when the primary seat keyboard currently has a Smithay
/// [`InputMethodKeyboardGrab`] installed.
#[must_use]
pub fn has_ime_keyboard_grab(state: &KylverState) -> bool {
    is_ime_keyboard_grab(&state.keyboard)
}

/// Unsets an active [`InputMethodKeyboardGrab`] on `state.keyboard` without disturbing any other
/// grab type (such as `xdg_popup` grabs). Returns `true` if an IME grab was removed.
pub fn unset_ime_keyboard_grab(state: &mut KylverState) -> bool {
    if has_ime_keyboard_grab(state) {
        let keyboard = state.keyboard.clone();
        keyboard.unset_grab(state);
        state.ime.clear_grabbed_physical_keys();
        crate::virtual_keyboard::on_ime_keyboard_grab_ended(state);
        true
    } else {
        false
    }
}

/// Synchronizes `zwp_text_input_v3` focus and IME lock-screen isolation with the current seat
/// keyboard focus target.
///
/// This function is safe to invoke directly from [`smithay::input::SeatHandler::focus_changed`]
/// while Smithay's `KeyboardHandle` internal mutex is held: it NEVER locks `state.keyboard`.
/// Callers outside `SeatHandler::focus_changed` that also want to tear down any active
/// [`InputMethodKeyboardGrab`] (such as session-lock entry) should call
/// [`clear_ime_for_session_lock`].
///
/// - When [`kylver_core::CompositorState::is_locked`] is `true`, or when focusing
///   [`FocusTarget::LockSurface`], [`FocusTarget::X11`], or `None`, clears `zwp_text_input_v3`
///   focus, resets cached cursor rectangles, and removes tracked IME popups.
/// - When unlocked and focusing [`FocusTarget::Wayland`] or [`FocusTarget::ShellPanel`], ensures
///   `seat.text_input()` targets that `wl_surface` without emitting duplicate `enter` events when
///   Smithay's `WlSurface` keyboard target already updated it.
pub fn sync_text_input_focus(state: &mut KylverState, focused: Option<&FocusTarget>) {
    let locked = state.core.is_locked();

    let target_surface = if locked {
        None
    } else {
        match focused {
            Some(FocusTarget::Wayland(surface) | FocusTarget::ShellPanel(surface)) => {
                Some(surface.clone())
            }
            Some(FocusTarget::X11(_) | FocusTarget::LockSurface(_)) | None => None,
        }
    };

    let text_input = state.seat.text_input().clone();
    let prev_focus = text_input.focus();
    let has_im = state.ime.has_input_method();

    match target_surface {
        Some(surface) => {
            let target_id = surface.id();
            if state.ime.last_focused_surface.as_ref() != Some(&target_id) {
                state.ime.last_cursor_rectangle = None;
                state.ime.pending_cursor_rectangle = None;
                state.ime.last_focused_surface = Some(target_id);
                state.ime.reset_active_text_input_state();
            }
            if prev_focus.as_ref() != Some(&surface) {
                state.ime.reset_active_text_input_state();
                if prev_focus.is_some() && has_im {
                    text_input.leave();
                }
                text_input.set_focus(Some(surface));
                if has_im {
                    text_input.enter();
                }
            }
        }
        None => {
            if prev_focus.is_some() {
                if has_im {
                    text_input.leave();
                }
                text_input.set_focus(None);
            }
            state.ime.last_focused_surface = None;
            state.ime.last_cursor_rectangle = None;
            state.ime.pending_cursor_rectangle = None;
            state.ime.reset_active_text_input_state();
            if state.ime.clear_popups() {
                state.needs_redraw = true;
            }
        }
    }
}

/// Tears down any active [`InputMethodKeyboardGrab`], clears `zwp_text_input_v3` focus, and
/// removes all tracked IME popups upon session lock.
///
/// Must NOT be called re-entrantly from inside [`smithay::input::SeatHandler::focus_changed`]
/// because unsetting the keyboard grab acquires Smithay's `KeyboardHandle` internal mutex.
pub fn clear_ime_for_session_lock(state: &mut KylverState) {
    let _ = unset_ime_keyboard_grab(state);
    sync_text_input_focus(state, None);
}

/// Outcome of routing a hardware keyboard event through [`route_hardware_key_with_ime`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImeKeyRouting<T> {
    /// The key event was forwarded directly to the active [`InputMethodKeyboardGrab`] (bypassing
    /// non-reserved compositor bindings). Callers must NOT run `KeyboardHandle::input` again, but
    /// may still notify idle/user activity on key press.
    HandledByIme,
    /// The key event either had no active IME grab, occurred during virtual keyboard re-entrancy,
    /// or matched [`should_bypass_ime_grab`], and was therefore processed through the caller's
    /// `compositor_filter`. Contains the filter's intercepted value, if any.
    Fallthrough(Option<T>),
}

/// Routes a hardware keyboard event through the Wayland IME grab arbitration layer while updating
/// XKB state exactly once.
///
/// - When [`kylver_core::CompositorState::is_locked`] is `true`, any lingering
///   [`InputMethodKeyboardGrab`] is immediately unset and the event always falls through to
///   `compositor_filter` / `FocusTarget::LockSurface`.
/// - When [`ImeState::is_virtual_keyboard_dispatching`] is `true` or no IME grab is active,
///   executes `KeyboardHandle::input` directly and returns [`ImeKeyRouting::Fallthrough`].
/// - When an IME grab is active and unlocked, evaluates [`should_bypass_ime_grab`] against both the
///   modified and raw keysyms; non-bypassed keys forward directly to [`InputMethodKeyboardGrab`]
///   ([`ImeKeyRouting::HandledByIme`]), while bypassed keys execute `compositor_filter`.
/// - If a bypassed event during overview or active drag-and-drop returns [`FilterResult::Forward`],
///   it is NOT leaked into [`InputMethodKeyboardGrab`]; if the session became locked during
///   `compositor_filter`, any active [`InputMethodKeyboardGrab`] is unset before forwarding.
pub fn route_hardware_key_with_ime<T, F>(
    state: &mut KylverState,
    keycode: Keycode,
    key_state: KeyState,
    serial: Serial,
    time: u32,
    compositor_filter: F,
) -> ImeKeyRouting<T>
where
    F: FnOnce(&mut KylverState, &ModifiersState, KeysymHandle<'_>) -> FilterResult<T>,
{
    if state.core.is_locked() {
        let _ = unset_ime_keyboard_grab(state);
    }

    let keyboard = state.keyboard.clone();
    let has_ime_grab = has_ime_keyboard_grab(state);
    if !state.core.is_locked() && state.ime.is_virtual_keyboard_dispatching() && has_ime_grab {
        let (decision, mods_changed) =
            keyboard.input_intercept(state, keycode, key_state, compositor_filter);
        return match decision {
            FilterResult::Intercept(val) => ImeKeyRouting::Fallthrough(Some(val)),
            FilterResult::Forward => {
                if let Some(focus) = keyboard.current_focus()
                    && let Some(surface) = focus.wl_surface()
                    && let Some(client) = surface.client()
                {
                    let wl_state: WlKeyState = key_state.into();
                    let evdev = keycode.raw().saturating_sub(8);
                    for kbd in keyboard.client_keyboards(&client) {
                        kbd.key(serial.into(), time, evdev, wl_state);
                    }
                    if mods_changed {
                        let seat = state.seat.clone();
                        let mods = keyboard.modifier_state();
                        KeyboardTarget::modifiers(&focus, &seat, state, mods, serial);
                    }
                }
                ImeKeyRouting::Fallthrough(None)
            }
        };
    }

    let ime_grab_active = !state.core.is_locked()
        && !state.shell.is_capture_overlay_visible()
        && !state.ime.is_virtual_keyboard_dispatching()
        && has_ime_grab;

    if !ime_grab_active {
        let intercepted =
            keyboard.input(state, keycode, key_state, serial, time, compositor_filter);
        return ImeKeyRouting::Fallthrough(intercepted);
    }

    struct PhysicalKeySnapshot {
        modifiers: ModifiersState,
        mod_sym: Keysym,
        raw_sym: Keysym,
        latin_sym: Option<Keysym>,
    }

    enum InterceptDecision<T> {
        ForwardToIme(PhysicalKeySnapshot),
        Bypass {
            result: FilterResult<T>,
            suppress_ime_forward: bool,
            snapshot: PhysicalKeySnapshot,
        },
    }

    let (decision, mods_changed) = keyboard.input_intercept(
        state,
        keycode,
        key_state,
        |state, modifiers, keysym_handle| {
            state.modifiers = *modifiers;
            let mod_sym = keysym_handle.modified_sym();
            let raw_sym = keysym_handle.raw_syms().first().copied().unwrap_or(mod_sym);
            let latin_sym = keysym_handle.raw_latin_sym_or_raw_current_sym();
            let snapshot = PhysicalKeySnapshot {
                modifiers: *modifiers,
                mod_sym,
                raw_sym,
                latin_sym,
            };
            let overview_active = state.core.is_overview_active();
            let dnd_active = state.dnd_active;
            let session_locked = state.core.is_locked();

            let bypass = state.is_key_suppressed(keycode)
                || should_bypass_ime_grab(
                    modifiers,
                    mod_sym,
                    overview_active,
                    dnd_active,
                    session_locked,
                )
                || should_bypass_ime_grab(
                    modifiers,
                    raw_sym,
                    overview_active,
                    dnd_active,
                    session_locked,
                );
            if bypass {
                InterceptDecision::Bypass {
                    result: compositor_filter(state, modifiers, keysym_handle),
                    suppress_ime_forward: overview_active || dnd_active,
                    snapshot,
                }
            } else {
                InterceptDecision::ForwardToIme(snapshot)
            }
        },
    );

    match decision {
        InterceptDecision::ForwardToIme(snapshot) => {
            match key_state {
                KeyState::Pressed => {
                    state.ime.record_grabbed_physical_key(ImeGrabbedKey {
                        keycode,
                        modifiers: snapshot.modifiers,
                        mod_sym: snapshot.mod_sym,
                        raw_sym: snapshot.raw_sym,
                        latin_sym: snapshot.latin_sym,
                        mods_changed,
                    });
                }
                KeyState::Released => {
                    state.ime.remove_grabbed_physical_key(keycode);
                }
            }
            keyboard.input_forward(state, keycode, key_state, serial, time, mods_changed);
            ImeKeyRouting::HandledByIme
        }
        InterceptDecision::Bypass {
            result: FilterResult::Intercept(val),
            ..
        } => {
            if key_state == KeyState::Released {
                state.ime.remove_grabbed_physical_key(keycode);
            }
            ImeKeyRouting::Fallthrough(Some(val))
        }
        InterceptDecision::Bypass {
            result: FilterResult::Forward,
            suppress_ime_forward,
            snapshot,
        } => {
            if state.core.is_locked() {
                let _ = unset_ime_keyboard_grab(state);
                keyboard.input_forward(state, keycode, key_state, serial, time, mods_changed);
            } else if !suppress_ime_forward {
                match key_state {
                    KeyState::Pressed => {
                        state.ime.record_grabbed_physical_key(ImeGrabbedKey {
                            keycode,
                            modifiers: snapshot.modifiers,
                            mod_sym: snapshot.mod_sym,
                            raw_sym: snapshot.raw_sym,
                            latin_sym: snapshot.latin_sym,
                            mods_changed,
                        });
                    }
                    KeyState::Released => {
                        state.ime.remove_grabbed_physical_key(keycode);
                    }
                }
                keyboard.input_forward(state, keycode, key_state, serial, time, mods_changed);
            } else if key_state == KeyState::Pressed {
                state.suppress_key(keycode);
            } else {
                state.ime.remove_grabbed_physical_key(keycode);
            }
            ImeKeyRouting::Fallthrough(None)
        }
    }
}

/// Recomputes clamped placement for a tracked `zwp_input_popup_surface_v2` when its `wl_surface`
/// commits a new buffer size. Returns `true` if `surface` was a tracked IME popup.
pub fn on_ime_popup_commit(
    state: &mut KylverState,
    surface: &WlSurface,
    fallback_size: Option<kylver_core::Size>,
) -> bool {
    if state.core.is_locked() {
        if state.ime.clear_popups() {
            state.needs_redraw = true;
        }
        return false;
    }

    let target_id = surface.id();
    let existing_popup = state
        .ime
        .popups
        .iter()
        .find(|entry| entry.surface.wl_surface().id() == target_id)
        .map(|entry| entry.surface.clone());

    let Some(mut popup) = existing_popup else {
        return false;
    };

    position_and_track_ime_popup(state, &mut popup, fallback_size);
    state.needs_redraw = true;
    true
}

/// Resolves the output-local logical geometry and owning [`OutputId`] for any IME parent surface
/// across all Kylver surface families:
/// 1. Managed Wayland `xdg_toplevel` windows (accounting for SSD [`kylver_ssd::SsdInsets`] and
///    client `xdg_surface::set_window_geometry` offsets).
/// 2. `kylver_shell_panel_v1` panels (Launcher, Wi-Fi popover, Search, Bar, etc.).
/// 3. `kylver_rune_surface_v1` windows (`kylver-settings`) and `xdg_popup`s.
///
/// Subsurface parent chains are traversed up to [`MAX_SURFACE_PARENT_DEPTH`] while accumulating
/// subsurface logical offsets.
#[must_use]
pub fn resolve_parent_geometry(
    state: &KylverState,
    surface: &WlSurface,
) -> (Rectangle<i32, Logical>, OutputId) {
    let mut root = surface.clone();
    let mut sub_offset = Point::<i32, Logical>::from((0, 0));
    let mut visited: Vec<ObjectId> = Vec::with_capacity(4);
    visited.push(root.id());

    for _ in 0..MAX_SURFACE_PARENT_DEPTH {
        let Some(parent) = get_parent(&root) else {
            break;
        };
        let parent_id = parent.id();
        if visited.contains(&parent_id) {
            break;
        }
        let loc = with_states(&root, |states| {
            states
                .cached_state
                .get::<SubsurfaceCachedState>()
                .current()
                .location
        });
        sub_offset.x = sub_offset.x.saturating_add(loc.x);
        sub_offset.y = sub_offset.y.saturating_add(loc.y);
        visited.push(parent_id);
        root = parent;
    }

    // Check `xdg_popup` surfaces first so popups anchored to toplevels resolve their exact
    // popup-relative offset on top of the parent toplevel's SSD-insetted content rect.
    if let Some(PopupKind::Xdg(xdg_popup)) = state.popups.find_popup(&root) {
        let popup_kind = PopupKind::Xdg(xdg_popup);
        let popup_geo = popup_kind.geometry();
        if let Ok(popup_root) = find_popup_root_surface(&popup_kind) {
            let (root_content_rect, output_id) =
                resolve_non_popup_root_geometry(state, &popup_root, false);
            let popup_loc = PopupManager::popups_for_surface(&popup_root)
                .find(|(p, _)| p.wl_surface().id() == root.id())
                .map_or_else(|| popup_geo.loc, |(_, loc)| loc);
            let x = root_content_rect
                .loc
                .x
                .saturating_add(popup_loc.x)
                .saturating_sub(popup_geo.loc.x)
                .saturating_add(sub_offset.x);
            let y = root_content_rect
                .loc
                .y
                .saturating_add(popup_loc.y)
                .saturating_sub(popup_geo.loc.y)
                .saturating_add(sub_offset.y);
            return (
                Rectangle::new(
                    (x, y).into(),
                    (popup_geo.size.w.max(0), popup_geo.size.h.max(0)).into(),
                ),
                output_id,
            );
        }
    }

    let (mut rect, output_id) = resolve_non_popup_root_geometry(state, &root, true);
    rect.loc.x = rect.loc.x.saturating_add(sub_offset.x);
    rect.loc.y = rect.loc.y.saturating_add(sub_offset.y);
    (rect, output_id)
}

fn resolve_non_popup_root_geometry(
    state: &KylverState,
    root: &WlSurface,
    apply_window_geo_offset: bool,
) -> (Rectangle<i32, Logical>, OutputId) {
    let root_id = root.id();

    // 1. Managed Wayland `xdg_toplevel` (also covers `kylver_rune_surface_v1` windows like
    //    `kylver-settings` attached to an `xdg_toplevel`).
    if let Some(&win_id) = state.surface_to_window.get(&root_id)
        && let Some(pose) = state.visual_pose(win_id)
    {
        let insets = crate::ssd_input::window_content_insets(
            state,
            win_id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let content_rect = insets.content_rect(pose.rect);
        let (anchor_dx, anchor_dy) = state.resize_anchor_offset_for_window(win_id, content_rect);
        let output_id = state
            .core
            .output_for_window(win_id)
            .unwrap_or_else(|| state.core.focused_output());
        let (out_x, out_y) = output_global_origin(state, output_id);
        let geo_offset = if apply_window_geo_offset {
            window_geometry_offset(root)
        } else {
            Point::from((0, 0))
        };
        let x = (content_rect.x + anchor_dx - out_x)
            .round()
            .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i32;
        let y = (content_rect.y + anchor_dy - out_y)
            .round()
            .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i32;
        let w = (content_rect.width.round().max(0.0) as i32).max(0);
        let h = (content_rect.height.round().max(0.0) as i32).max(0);
        return (
            Rectangle::new(
                (
                    x.saturating_sub(geo_offset.x),
                    y.saturating_sub(geo_offset.y),
                )
                    .into(),
                (w, h).into(),
            ),
            output_id,
        );
    }

    // 2. Privileged `kylver_shell_panel_v1` panels (StartMenu Launcher, Wi-Fi password popover,
    //    Search, Bar, Modals — `panel.geometry` is already output-local logical coordinates).
    if let Some(panel) = state.shell.panels().find(|p| p.surface.id() == root_id) {
        let output_id = panel
            .output_id
            .unwrap_or_else(|| state.core.focused_output());
        let w = i32::try_from(panel.geometry.width).unwrap_or(i32::MAX);
        let h = i32::try_from(panel.geometry.height).unwrap_or(i32::MAX);
        return (
            Rectangle::new((panel.geometry.x, panel.geometry.y).into(), (w, h).into()),
            output_id,
        );
    }

    // 3. Standalone `kylver_rune_surface_v1` attachment not yet mapped as an `xdg_toplevel`.
    if let Some(rune_record) = state.rune_surfaces.surface(&root_id) {
        let size = rune_record.logical_size().map_or_else(
            || Size::from((0, 0)),
            |sz| Size::from((sz.width, sz.height)),
        );
        return (
            Rectangle::new((0, 0).into(), size),
            state.core.focused_output(),
        );
    }

    (Rectangle::default(), state.core.focused_output())
}

fn output_global_origin(state: &KylverState, output_id: OutputId) -> (f32, f32) {
    state
        .core
        .output(output_id)
        .map_or((0.0, 0.0), |out| (out.logical_rect.x, out.logical_rect.y))
}

fn output_logical_size(state: &KylverState, output_id: OutputId) -> Size<i32, Logical> {
    if let Some(out) = state.core.output(output_id) {
        let w = (out.logical_rect.width.round() as i32).max(1);
        let h = (out.logical_rect.height.round() as i32).max(1);
        return Size::from((w, h));
    }
    let fallback = state.core.output_size();
    Size::from((fallback.width.max(1), fallback.height.max(1)))
}

fn position_and_track_ime_popup(
    state: &mut KylverState,
    surface: &mut PopupSurface,
    fallback_size: Option<kylver_core::Size>,
) {
    let (parent_rect, output_id) = match surface.get_parent() {
        Some(parent) => resolve_parent_geometry(state, &parent.surface),
        None => (Rectangle::default(), state.core.focused_output()),
    };

    let raw_cursor_rect = surface.text_input_rectangle();
    let cursor_rect = if raw_cursor_rect == Rectangle::default() {
        state.ime.last_cursor_rectangle().unwrap_or(raw_cursor_rect)
    } else {
        state.ime.set_last_cursor_rectangle(Some(raw_cursor_rect));
        raw_cursor_rect
    };

    let popup_size = resolve_committed_surface_size(
        surface.wl_surface(),
        state.track_renderer_buffers,
        fallback_size,
    )
    .map_or_else(
        || Size::<i32, Logical>::from((0, 0)),
        |sz| Size::from((sz.width.max(0), sz.height.max(0))),
    );

    let output_size = output_logical_size(state, output_id);
    let origin = compute_ime_popup_position(parent_rect, cursor_rect, popup_size, output_size);

    // Update Smithay's parent-relative location without overwriting `text_input_rectangle`.
    surface.set_location(Point::from((
        origin.x.saturating_sub(parent_rect.loc.x),
        origin.y.saturating_sub(parent_rect.loc.y),
    )));

    // Emit `zwp_input_popup_surface_v2::text_input_rectangle` relative to the popup surface origin.
    let rel_x = parent_rect
        .loc
        .x
        .saturating_add(cursor_rect.loc.x)
        .saturating_sub(origin.x);
    let rel_y = parent_rect
        .loc
        .y
        .saturating_add(cursor_rect.loc.y)
        .saturating_sub(origin.y);
    surface.surface_role.text_input_rectangle(
        rel_x,
        rel_y,
        cursor_rect.size.w.max(0),
        cursor_rect.size.h.max(0),
    );

    state.ime.upsert_popup(surface.clone(), origin, output_id);
}

impl InputMethodHandler for KylverState {
    fn new_popup(&mut self, mut surface: PopupSurface) {
        if self.core.is_locked() {
            debug!("suppressing zwp_input_popup_surface_v2 while session is locked");
            return;
        }
        position_and_track_ime_popup(self, &mut surface, None);
        self.needs_redraw = true;
    }

    fn dismiss_popup(&mut self, surface: PopupSurface) {
        if self.ime.remove_popup(&surface) {
            self.needs_redraw = true;
        }
    }

    fn popup_repositioned(&mut self, mut surface: PopupSurface) {
        if self.core.is_locked() {
            if self.ime.clear_popups() {
                self.needs_redraw = true;
            }
            return;
        }
        position_and_track_ime_popup(self, &mut surface, None);
        self.needs_redraw = true;
    }

    fn parent_geometry(&self, parent: &WlSurface) -> Rectangle<i32, Logical> {
        resolve_parent_geometry(self, parent).0
    }
}

// ---------------------------------------------------------------------------
// Wayland protocol delegation with lock-screen, DoS, and re-entrancy guards
// ---------------------------------------------------------------------------

/// Zero-sized inert user-data tag for Wayland IME objects created while the session is locked or
/// rejected due to a duplicate `zwp_input_method_manager_v2::get_input_method` request.
#[derive(Debug, Clone, Copy, Default)]
struct InertImeResource;

impl Dispatch<ZwpInputMethodV2, InertImeResource> for KylverState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZwpInputMethodV2,
        request: zwp_input_method_v2::Request,
        _data: &InertImeResource,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwp_input_method_v2::Request::GrabKeyboard { keyboard } => {
                let _ = data_init.init(keyboard, InertImeResource);
            }
            zwp_input_method_v2::Request::GetInputPopupSurface { id, .. } => {
                let _ = data_init.init(id, InertImeResource);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpInputMethodKeyboardGrabV2, InertImeResource> for KylverState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZwpInputMethodKeyboardGrabV2,
        _request: zwp_input_method_keyboard_grab_v2::Request,
        _data: &InertImeResource,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<ZwpInputPopupSurfaceV2, InertImeResource> for KylverState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZwpInputPopupSurfaceV2,
        _request: zwp_input_popup_surface_v2::Request,
        _data: &InertImeResource,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

delegate_global_dispatch!(KylverState: [
    ZwpTextInputManagerV3: ()
] => TextInputManagerState);

delegate_dispatch!(KylverState: [
    ZwpTextInputManagerV3: ()
] => TextInputManagerState);

impl Dispatch<ZwpTextInputV3, TextInputUserData> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ZwpTextInputV3,
        request: zwp_text_input_v3::Request,
        data: &TextInputUserData,
        dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        // Guard against sandboxed/untrusted client DoS panics: Smithay 0.7.0 calls
        // `.into_result().unwrap()` on `cause`, `hint`, and `purpose` inside
        // `TextInputManagerState::request`. Drop invalid wire enums before delegation.
        if matches!(
            &request,
            zwp_text_input_v3::Request::SetTextChangeCause { cause } if cause.into_result().is_err()
        ) {
            debug!("ignoring zwp_text_input_v3 set_text_change_cause with unknown wire enum");
            return;
        }
        if matches!(
            &request,
            zwp_text_input_v3::Request::SetContentType { hint, purpose }
                if hint.into_result().is_err() || purpose.into_result().is_err()
        ) {
            debug!("ignoring zwp_text_input_v3 set_content_type with unknown wire enum");
            return;
        }

        let resource_id = resource.id();
        let is_commit = matches!(&request, zwp_text_input_v3::Request::Commit);
        let commit_serial = if is_commit {
            let inst = state
                .ime
                .text_input_instances
                .entry(resource_id.clone())
                .or_default();
            inst.serial = inst.serial.wrapping_add(1);
            Some(inst.serial)
        } else {
            None
        };

        let mut pending_enable_for_commit: Option<bool> = None;
        let mut is_focused_client = false;

        if state.core.is_locked() {
            // Ensure text-input focus is cleared so Smithay still increments commit serials
            // (preventing protocol desync on unlock) while discarding all IME activation and
            // surrounding-text traffic while locked.
            let text_input = state.seat.text_input().clone();
            if text_input.focus().is_some() {
                if state.ime.has_input_method() {
                    text_input.leave();
                }
                text_input.set_focus(None);
            }
            state.ime.last_focused_surface = None;
            state.ime.pending_cursor_rectangle = None;
            state.ime.last_cursor_rectangle = None;
            state.ime.reset_active_text_input_state();
        } else {
            is_focused_client = state
                .seat
                .text_input()
                .focus()
                .is_some_and(|focus| focus.id().same_client_as(&resource_id));
            if is_focused_client {
                match &request {
                    zwp_text_input_v3::Request::Enable => {
                        let inst = state
                            .ime
                            .text_input_instances
                            .entry(resource_id.clone())
                            .or_default();
                        inst.pending_enable = Some(true);
                    }
                    zwp_text_input_v3::Request::Disable => {
                        let inst = state
                            .ime
                            .text_input_instances
                            .entry(resource_id.clone())
                            .or_default();
                        inst.pending_enable = Some(false);
                        state.ime.pending_cursor_rectangle = None;
                    }
                    zwp_text_input_v3::Request::SetCursorRectangle {
                        x,
                        y,
                        width,
                        height,
                    } => {
                        state.ime.pending_cursor_rectangle = Some(Rectangle::new(
                            (*x, *y).into(),
                            ((*width).max(0), (*height).max(0)).into(),
                        ));
                    }
                    zwp_text_input_v3::Request::Commit => {
                        if let Some(rect) = state.ime.pending_cursor_rectangle.take() {
                            state.ime.last_cursor_rectangle = Some(rect);
                        }
                        pending_enable_for_commit = state
                            .ime
                            .text_input_instances
                            .get_mut(&resource_id)
                            .and_then(|inst| inst.pending_enable.take());
                    }
                    _ => {}
                }
            }
        }

        let is_destroy = matches!(&request, zwp_text_input_v3::Request::Destroy);
        if is_destroy {
            state.ime.remove_text_input_instance(&resource_id);
        }

        <TextInputManagerState as Dispatch<ZwpTextInputV3, TextInputUserData, Self>>::request(
            state, client, resource, request, data, dhandle, data_init,
        );

        // Smithay 0.7 only emits `zwp_text_input_v3.done` when the IME daemon issues
        // `zwp_input_method_v2.commit`, never in response to client-side `zwp_text_input_v3.commit`.
        // Emit `done(serial)` here so clients waiting for their commit serial to advance (e.g.
        // JetBrains IDEs) do not stall when no IME is running or when the IME does not reply.
        if let Some(serial) = commit_serial
            && !state.core.is_locked()
            && is_focused_client
        {
            let blocked_by_other_active = state
                .ime
                .active_text_input_id
                .as_ref()
                .is_some_and(|active_id| *active_id != resource_id);
            if !blocked_by_other_active {
                let should_send_done = match pending_enable_for_commit {
                    Some(true) => {
                        state.ime.active_text_input_id = Some(resource_id.clone());
                        if let Some(inst) = state.ime.text_input_instances.get_mut(&resource_id) {
                            inst.enabled = true;
                        }
                        state.ime.active_im_preedit = None;
                        state.ime.pending_im_preedit = None;
                        state.ime.im_has_pending_events = false;
                        true
                    }
                    Some(false) => {
                        if state.ime.active_text_input_id.as_ref() == Some(&resource_id) {
                            state.ime.active_text_input_id = None;
                        }
                        if let Some(inst) = state.ime.text_input_instances.get_mut(&resource_id) {
                            inst.enabled = false;
                        }
                        state.ime.active_im_preedit = None;
                        state.ime.pending_im_preedit = None;
                        state.ime.im_has_pending_events = false;
                        true
                    }
                    None => {
                        state.ime.active_text_input_id.as_ref() == Some(&resource_id)
                            && state
                                .ime
                                .text_input_instances
                                .get(&resource_id)
                                .is_some_and(|inst| inst.enabled)
                            && !state.ime.im_has_pending_events
                    }
                };
                if should_send_done {
                    if let Some(preedit) = state.ime.active_im_preedit.as_ref() {
                        resource.preedit_string(
                            Some(preedit.text.clone()),
                            preedit.cursor_begin,
                            preedit.cursor_end,
                        );
                    }
                    resource.done(serial);
                }
            }
        }
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        resource: &ZwpTextInputV3,
        data: &TextInputUserData,
    ) {
        state.ime.remove_text_input_instance(&resource.id());
        <TextInputManagerState as Dispatch<ZwpTextInputV3, TextInputUserData, Self>>::destroyed(
            state, client, resource, data,
        );
    }
}

delegate_global_dispatch!(KylverState: [
    ZwpInputMethodManagerV2: InputMethodManagerGlobalData
] => InputMethodManagerState);

impl Dispatch<ZwpInputMethodManagerV2, ()> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ZwpInputMethodManagerV2,
        request: zwp_input_method_manager_v2::Request,
        data: &(),
        dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwp_input_method_manager_v2::Request::GetInputMethod { seat, input_method } => {
                if state.ime.has_input_method() {
                    // Work around Smithay 0.7.0's duplicate `GetInputMethod` bug (which sends
                    // `unavailable` to the existing active IME instead of the new duplicate):
                    // initialize the duplicate as inert and send `unavailable` to the newcomer.
                    debug!("rejecting duplicate zwp_input_method_v2 binding with unavailable");
                    let im = data_init.init(input_method, InertImeResource);
                    im.unavailable();
                    return;
                }
                state.ime.active_input_method_count =
                    state.ime.active_input_method_count.saturating_add(1);
                state.ime.active_input_method_client = Some(client.id());
                // Smithay sends `zwp_text_input_v3.enter` to any focused text input when an IME
                // attaches, invalidating prior enabled state until the client re-enables.
                state.ime.reset_active_text_input_state();
                <InputMethodManagerState as Dispatch<ZwpInputMethodManagerV2, (), Self>>::request(
                    state,
                    client,
                    resource,
                    zwp_input_method_manager_v2::Request::GetInputMethod { seat, input_method },
                    data,
                    dhandle,
                    data_init,
                );
            }
            other => {
                <InputMethodManagerState as Dispatch<ZwpInputMethodManagerV2, (), Self>>::request(
                    state, client, resource, other, data, dhandle, data_init,
                );
            }
        }
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        resource: &ZwpInputMethodManagerV2,
        data: &(),
    ) {
        <InputMethodManagerState as Dispatch<ZwpInputMethodManagerV2, (), Self>>::destroyed(
            state, client, resource, data,
        );
    }
}

impl Dispatch<ZwpInputMethodKeyboardGrabV2, InputMethodKeyboardUserData<Self>> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ZwpInputMethodKeyboardGrabV2,
        request: zwp_input_method_keyboard_grab_v2::Request,
        data: &InputMethodKeyboardUserData<Self>,
        dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        <InputMethodManagerState as Dispatch<
            ZwpInputMethodKeyboardGrabV2,
            InputMethodKeyboardUserData<Self>,
            Self,
        >>::request(state, client, resource, request, data, dhandle, data_init);
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        resource: &ZwpInputMethodKeyboardGrabV2,
        data: &InputMethodKeyboardUserData<Self>,
    ) {
        <InputMethodManagerState as Dispatch<
            ZwpInputMethodKeyboardGrabV2,
            InputMethodKeyboardUserData<Self>,
            Self,
        >>::destroyed(state, client, resource, data);
        state.ime.clear_grabbed_physical_keys();
        crate::virtual_keyboard::on_ime_keyboard_grab_ended(state);
    }
}

impl Dispatch<ZwpInputPopupSurfaceV2, InputMethodPopupSurfaceUserData> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ZwpInputPopupSurfaceV2,
        request: zwp_input_popup_surface_v2::Request,
        data: &InputMethodPopupSurfaceUserData,
        dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        <InputMethodManagerState as Dispatch<
            ZwpInputPopupSurfaceV2,
            InputMethodPopupSurfaceUserData,
            Self,
        >>::request(state, client, resource, request, data, dhandle, data_init);
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        resource: &ZwpInputPopupSurfaceV2,
        data: &InputMethodPopupSurfaceUserData,
    ) {
        <InputMethodManagerState as Dispatch<
            ZwpInputPopupSurfaceV2,
            InputMethodPopupSurfaceUserData,
            Self,
        >>::destroyed(state, client, resource, data);
        if state.ime.prune_dead_popups() {
            state.needs_redraw = true;
        }
    }
}

impl Dispatch<ZwpInputMethodV2, InputMethodUserData<Self>> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ZwpInputMethodV2,
        request: zwp_input_method_v2::Request,
        data: &InputMethodUserData<Self>,
        dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if state.core.is_locked() {
            match request {
                zwp_input_method_v2::Request::CommitString { .. }
                | zwp_input_method_v2::Request::SetPreeditString { .. }
                | zwp_input_method_v2::Request::DeleteSurroundingText { .. }
                | zwp_input_method_v2::Request::Commit { .. } => {
                    debug!("ignoring zwp_input_method_v2 text request while session is locked");
                    return;
                }
                zwp_input_method_v2::Request::GrabKeyboard { keyboard } => {
                    debug!(
                        "rejecting zwp_input_method_v2 grab_keyboard with inert resource while session is locked"
                    );
                    let _ = data_init.init(keyboard, InertImeResource);
                    return;
                }
                zwp_input_method_v2::Request::GetInputPopupSurface { id, .. } => {
                    debug!(
                        "rejecting zwp_input_method_v2 get_input_popup_surface with inert resource while session is locked"
                    );
                    let _ = data_init.init(id, InertImeResource);
                    return;
                }
                zwp_input_method_v2::Request::Destroy => {}
                _ => {
                    debug!("ignoring unknown zwp_input_method_v2 request while session is locked");
                    return;
                }
            }
        }

        match &request {
            zwp_input_method_v2::Request::SetPreeditString {
                text,
                cursor_begin,
                cursor_end,
            } => {
                if state.ime.active_text_input_id.is_some() {
                    state.ime.im_has_pending_events = true;
                    state.ime.pending_im_preedit = if text.is_empty() {
                        None
                    } else {
                        Some(ActivePreedit {
                            text: text.clone(),
                            cursor_begin: *cursor_begin,
                            cursor_end: *cursor_end,
                        })
                    };
                }
            }
            zwp_input_method_v2::Request::CommitString { .. }
            | zwp_input_method_v2::Request::DeleteSurroundingText { .. } => {
                if state.ime.active_text_input_id.is_some() {
                    state.ime.im_has_pending_events = true;
                }
            }
            zwp_input_method_v2::Request::Commit { .. } => {
                state.ime.im_has_pending_events = false;
                state.ime.active_im_preedit = state.ime.pending_im_preedit.take();
            }
            _ => {}
        }

        <InputMethodManagerState as Dispatch<ZwpInputMethodV2, InputMethodUserData<Self>, Self>>::request(
            state, client, resource, request, data, dhandle, data_init,
        );
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        resource: &ZwpInputMethodV2,
        data: &InputMethodUserData<Self>,
    ) {
        state.ime.active_input_method_count = state.ime.active_input_method_count.saturating_sub(1);
        if state.ime.active_input_method_count == 0 {
            state.ime.active_input_method_client = None;
            state.ime.clear_grabbed_physical_keys();
        }
        state.ime.reset_active_text_input_state();
        <InputMethodManagerState as Dispatch<ZwpInputMethodV2, InputMethodUserData<Self>, Self>>::destroyed(
            state, client, resource, data,
        );
        if state.ime.clear_popups() {
            state.needs_redraw = true;
        }
    }
}

// `zwp_virtual_keyboard_manager_v1` and `zwp_virtual_keyboard_v1` dispatch are implemented in
// `crate::virtual_keyboard` so virtual-keyboard input routes through `KylverState::handle_key_event`
// and releases held keys & modifiers cleanly on destroy.

#[cfg(test)]
mod tests {
    use std::{collections::BTreeSet, os::unix::net::UnixStream, sync::Arc};

    use kylver_core::{Action, Rect, Size as CoreSize};
    use kylver_protocol::wayland::client::{
        kylver_shell_manager_v1::{
            self as client_shell_mgr, KylverShellManagerV1 as ClientShellManager,
            PanelLayer as ClientPanelLayer, PanelRole as ClientPanelRole,
        },
        kylver_shell_panel_v1::{
            self as client_shell_panel, KylverShellPanelV1 as ClientShellPanel,
        },
    };
    use kylver_ssd::SsdInsets;
    use smithay::{
        backend::input::{KeyState, Keycode},
        input::keyboard::{FilterResult, Keysym, ModifiersState, xkb},
        reexports::wayland_server::{Display, Resource},
        utils::{Point, Rectangle, SERIAL_COUNTER, Size},
        wayland::{
            input_method::InputMethodHandler, security_context::SecurityContext,
            text_input::TextInputSeat,
        },
    };
    use wayland_client::{
        Connection, Dispatch, EventQueue, QueueHandle,
        protocol::{
            wl_compositor::{self, WlCompositor},
            wl_registry::{self, WlRegistry},
            wl_seat::{self, WlSeat},
            wl_subcompositor::{self, WlSubcompositor},
            wl_subsurface::{self, WlSubsurface},
            wl_surface::{self, WlSurface},
        },
    };
    use wayland_protocols::wp::text_input::zv3::client::{
        zwp_text_input_manager_v3::{self, ZwpTextInputManagerV3},
        zwp_text_input_v3::{self, ZwpTextInputV3},
    };
    use wayland_protocols::xdg::shell::client::{
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::{self, XdgToplevel},
        xdg_wm_base::{self, XdgWmBase},
    };

    use super::{
        IME_POPUP_CARET_GAP_PX, ImeKeyRouting, ImeState, compute_ime_popup_position,
        route_hardware_key_with_ime, should_bypass_ime_grab, sync_text_input_focus,
    };
    use crate::{
        focus::FocusTarget,
        state::{ClientState, KylverState},
    };

    // -----------------------------------------------------------------------
    // Pure unit tests: `compute_ime_popup_position`
    // -----------------------------------------------------------------------

    #[test]
    fn popup_position_anchors_below_caret_in_normal_case() {
        let parent = Rectangle::new((100, 50).into(), (800, 600).into());
        let cursor = Rectangle::new((20, 40).into(), (2, 18).into());
        let popup = Size::from((240, 160));
        let output = Size::from((1920, 1080));

        let pos = compute_ime_popup_position(parent, cursor, popup, output);
        assert_eq!(
            pos,
            Point::from((120, 50 + 40 + 18 + IME_POPUP_CARET_GAP_PX))
        );
    }

    #[test]
    fn popup_position_flips_above_caret_near_bottom_edge() {
        let parent = Rectangle::new((100, 880).into(), (800, 200).into());
        let cursor = Rectangle::new((30, 100).into(), (2, 20).into());
        let popup = Size::from((240, 160));
        let output = Size::from((1920, 1080));

        // Caret Y = 980, below_y = 1004, 1004 + 160 = 1164 > 1080 -> flip above to 980 - 160 - 4 = 816.
        let pos = compute_ime_popup_position(parent, cursor, popup, output);
        assert_eq!(pos, Point::from((130, 816)));
    }

    #[test]
    fn popup_position_clamps_right_and_left_edges() {
        let output = Size::from((1920, 1080));
        let popup = Size::from((260, 140));

        // Right edge overflow: caret_x = 1800 -> clamped to 1920 - 260 = 1660.
        let right_parent = Rectangle::new((1700, 100).into(), (220, 400).into());
        let right_cursor = Rectangle::new((100, 20).into(), (2, 18).into());
        let right_pos = compute_ime_popup_position(right_parent, right_cursor, popup, output);
        assert_eq!(right_pos, Point::from((1660, 142)));

        // Left edge negative overflow: caret_x = -40 -> clamped to 0.
        let left_parent = Rectangle::new((-50, 100).into(), (300, 400).into());
        let left_cursor = Rectangle::new((10, 20).into(), (2, 18).into());
        let left_pos = compute_ime_popup_position(left_parent, left_cursor, popup, output);
        assert_eq!(left_pos, Point::from((0, 142)));
    }

    #[test]
    fn popup_position_clamps_cleanly_on_narrow_output() {
        let parent = Rectangle::new((50, 50).into(), (200, 100).into());
        let cursor = Rectangle::new((40, 40).into(), (2, 16).into());
        let popup = Size::from((400, 300));
        let output = Size::from((320, 200));

        let pos = compute_ime_popup_position(parent, cursor, popup, output);
        assert_eq!(pos, Point::from((0, 0)));
    }

    #[test]
    fn popup_position_accounts_for_ssd_inset_offset() {
        let outer = Rect::new(100.0, 50.0, 800.0, 600.0);
        let insets = SsdInsets {
            top: 32.0,
            left: 2.0,
            right: 2.0,
            bottom: 2.0,
        };
        let content = insets.content_rect(outer);
        let parent_rect = Rectangle::new(
            (content.x.round() as i32, content.y.round() as i32).into(),
            (content.width.round() as i32, content.height.round() as i32).into(),
        );
        let cursor = Rectangle::new((20, 10).into(), (2, 18).into());
        let popup = Size::from((220, 120));
        let output = Size::from((1920, 1080));

        // Expected X = 100 + 2 + 20 = 122; Expected Y = 50 + 32 + 10 + 18 + 4 = 114.
        let pos = compute_ime_popup_position(parent_rect, cursor, popup, output);
        assert_eq!(pos, Point::from((122, 114)));
    }

    // -----------------------------------------------------------------------
    // Pure unit tests: `should_bypass_ime_grab`
    // -----------------------------------------------------------------------

    #[test]
    fn ime_grab_bypass_enforces_lock_vt_overview_dnd_super_and_alt_tab() {
        let plain = ModifiersState::default();
        let ctrl_alt = ModifiersState {
            ctrl: true,
            alt: true,
            ..ModifiersState::default()
        };
        let super_mod = ModifiersState {
            logo: true,
            ..ModifiersState::default()
        };
        let alt_mod = ModifiersState {
            alt: true,
            ..ModifiersState::default()
        };
        let ctrl_mod = ModifiersState {
            ctrl: true,
            ..ModifiersState::default()
        };

        // 1. Session locked ALWAYS bypasses IME grab (even plain password characters).
        assert!(should_bypass_ime_grab(
            &plain,
            Keysym::from(xkb::keysyms::KEY_a),
            false,
            false,
            true,
        ));

        // 2. VT switch (`XF86_Switch_VT_1..=12` and raw `Ctrl+Alt+F1..F12`) ALWAYS bypasses.
        assert!(should_bypass_ime_grab(
            &ctrl_alt,
            Keysym::from(xkb::keysyms::KEY_XF86Switch_VT_2),
            false,
            false,
            false,
        ));
        assert!(should_bypass_ime_grab(
            &ctrl_alt,
            Keysym::from(xkb::keysyms::KEY_F1),
            false,
            false,
            false,
        ));
        assert!(should_bypass_ime_grab(
            &ctrl_alt,
            Keysym::from(xkb::keysyms::KEY_F12),
            false,
            false,
            false,
        ));

        // 3. `Super+Space` and any `Super` chord ALWAYS bypasses.
        assert!(should_bypass_ime_grab(
            &super_mod,
            Keysym::from(xkb::keysyms::KEY_space),
            false,
            false,
            false,
        ));

        // 4. Hardware Print, lock, and power/sleep/suspend/hibernate keys ALWAYS bypass.
        for raw_key in [
            xkb::keysyms::KEY_Print,
            xkb::keysyms::KEY_XF86ScreenSaver,
            xkb::keysyms::KEY_XF86PowerOff,
            xkb::keysyms::KEY_XF86Sleep,
            xkb::keysyms::KEY_XF86Suspend,
            xkb::keysyms::KEY_XF86Hibernate,
        ] {
            assert!(
                should_bypass_ime_grab(&plain, Keysym::from(raw_key), false, false, false),
                "hardware key {raw_key:#x} must bypass IME keyboard grab"
            );
        }

        // 5. `Alt+Tab` and `Alt+Shift+Tab` (`ISO_Left_Tab`) ALWAYS bypass.
        assert!(should_bypass_ime_grab(
            &alt_mod,
            Keysym::from(xkb::keysyms::KEY_Tab),
            false,
            false,
            false,
        ));
        assert!(should_bypass_ime_grab(
            &alt_mod,
            Keysym::from(xkb::keysyms::KEY_ISO_Left_Tab),
            false,
            false,
            false,
        ));

        // 5. Overview mode ALWAYS bypasses.
        assert!(should_bypass_ime_grab(
            &plain,
            Keysym::from(xkb::keysyms::KEY_a),
            true,
            false,
            false,
        ));

        // 6. Active DnD + Escape bypasses; plain Escape without DnD goes to IME (cancel candidate).
        assert!(should_bypass_ime_grab(
            &plain,
            Keysym::from(xkb::keysyms::KEY_Escape),
            false,
            true,
            false,
        ));
        assert!(!should_bypass_ime_grab(
            &plain,
            Keysym::from(xkb::keysyms::KEY_Escape),
            false,
            false,
            false,
        ));

        // 7. Normal CJK typing & IME toggle (`Ctrl+Space`) MUST NOT bypass IME grab.
        for sym in [
            xkb::keysyms::KEY_a,
            xkb::keysyms::KEY_n,
            xkb::keysyms::KEY_Return,
            xkb::keysyms::KEY_space,
            xkb::keysyms::KEY_BackSpace,
        ] {
            assert!(
                !should_bypass_ime_grab(&plain, Keysym::from(sym), false, false, false),
                "normal typing keysym 0x{sym:x} must flow to IME grab"
            );
        }
        assert!(
            !should_bypass_ime_grab(
                &ctrl_mod,
                Keysym::from(xkb::keysyms::KEY_space),
                false,
                false,
                false,
            ),
            "Ctrl+Space IME toggle must flow to IME grab"
        );
    }

    #[test]
    fn virtual_keyboard_dispatch_guard_is_raii_and_panic_safe() {
        let ime = ImeState::new();
        assert_eq!(ime.virtual_keyboard_dispatch_depth(), 0);
        assert!(!ime.is_virtual_keyboard_dispatching());

        {
            let _outer = ime.enter_virtual_keyboard_dispatch();
            assert_eq!(ime.virtual_keyboard_dispatch_depth(), 1);
            assert!(ime.is_virtual_keyboard_dispatching());

            let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _inner = ime.enter_virtual_keyboard_dispatch();
                assert_eq!(ime.virtual_keyboard_dispatch_depth(), 2);
                panic!("simulated unwind during virtual keyboard dispatch");
            }));
            assert!(panicked.is_err());
            assert_eq!(
                ime.virtual_keyboard_dispatch_depth(),
                1,
                "inner RAII guard must decrement depth on panic unwind"
            );
        }

        assert_eq!(ime.virtual_keyboard_dispatch_depth(), 0);
        assert!(!ime.is_virtual_keyboard_dispatching());
    }

    // -----------------------------------------------------------------------
    // Headless Wayland protocol & security gating tests
    // -----------------------------------------------------------------------

    #[derive(Default)]
    struct GlobalsProbeClient {
        globals: BTreeSet<String>,
        compositor: Option<WlCompositor>,
        subcompositor: Option<WlSubcompositor>,
        wm_base: Option<XdgWmBase>,
        seat: Option<WlSeat>,
        text_input_mgr: Option<ZwpTextInputManagerV3>,
        shell_mgr: Option<ClientShellManager>,
        text_input_entered: Vec<WlSurface>,
        text_input_left: usize,
    }

    impl Dispatch<WlRegistry, ()> for GlobalsProbeClient {
        fn event(
            state: &mut Self,
            registry: &WlRegistry,
            event: wl_registry::Event,
            (): &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
            {
                state.globals.insert(interface.clone());
                match interface.as_str() {
                    "wl_compositor" => {
                        state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                    }
                    "wl_subcompositor" => {
                        state.subcompositor = Some(registry.bind(name, version.min(1), qh, ()));
                    }
                    "xdg_wm_base" => {
                        state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                    }
                    "wl_seat" => {
                        state.seat = Some(registry.bind(name, version.min(7), qh, ()));
                    }
                    "zwp_text_input_manager_v3" => {
                        state.text_input_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                    }
                    "kylver_shell_manager_v1" => {
                        state.shell_mgr = Some(registry.bind(name, version.min(4), qh, ()));
                    }
                    _ => {}
                }
            }
        }
    }

    impl Dispatch<WlCompositor, ()> for GlobalsProbeClient {
        fn event(
            _: &mut Self,
            _: &WlCompositor,
            _: wl_compositor::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<WlSubcompositor, ()> for GlobalsProbeClient {
        fn event(
            _: &mut Self,
            _: &WlSubcompositor,
            _: wl_subcompositor::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<WlSubsurface, ()> for GlobalsProbeClient {
        fn event(
            _: &mut Self,
            _: &WlSubsurface,
            _: wl_subsurface::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<ClientShellManager, ()> for GlobalsProbeClient {
        fn event(
            _: &mut Self,
            _: &ClientShellManager,
            _: client_shell_mgr::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<ClientShellPanel, ()> for GlobalsProbeClient {
        fn event(
            _: &mut Self,
            _: &ClientShellPanel,
            _: client_shell_panel::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<WlSurface, ()> for GlobalsProbeClient {
        fn event(
            _: &mut Self,
            _: &WlSurface,
            _: wl_surface::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<WlSeat, ()> for GlobalsProbeClient {
        fn event(
            _: &mut Self,
            _: &WlSeat,
            _: wl_seat::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<XdgWmBase, ()> for GlobalsProbeClient {
        fn event(
            _: &mut Self,
            wm_base: &XdgWmBase,
            event: xdg_wm_base::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = event {
                wm_base.pong(serial);
            }
        }
    }
    impl Dispatch<XdgSurface, ()> for GlobalsProbeClient {
        fn event(
            _: &mut Self,
            xdg_surface: &XdgSurface,
            event: xdg_surface::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = event {
                xdg_surface.ack_configure(serial);
            }
        }
    }
    impl Dispatch<XdgToplevel, ()> for GlobalsProbeClient {
        fn event(
            _: &mut Self,
            _: &XdgToplevel,
            _: xdg_toplevel::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<ZwpTextInputManagerV3, ()> for GlobalsProbeClient {
        fn event(
            _: &mut Self,
            _: &ZwpTextInputManagerV3,
            _: zwp_text_input_manager_v3::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl Dispatch<ZwpTextInputV3, ()> for GlobalsProbeClient {
        fn event(
            state: &mut Self,
            _: &ZwpTextInputV3,
            event: zwp_text_input_v3::Event,
            (): &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                zwp_text_input_v3::Event::Enter { surface } => {
                    state.text_input_entered.push(surface);
                }
                zwp_text_input_v3::Event::Leave { .. } => {
                    state.text_input_left += 1;
                }
                _ => {}
            }
        }
    }

    fn pump_probe(
        display: &mut Display<KylverState>,
        state: &mut KylverState,
        conn: &Connection,
        queue: &mut EventQueue<GlobalsProbeClient>,
        client: &mut GlobalsProbeClient,
    ) {
        for _ in 0..4 {
            let _ = conn.flush();
            display.dispatch_clients(state).expect("dispatch server");
            display.flush_clients().expect("flush server");
            if let Some(guard) = queue.prepare_read() {
                let _ = guard.read();
            }
            queue.dispatch_pending(client).expect("dispatch client");
            let _ = conn.flush();
        }
    }

    #[test]
    fn ime_globals_enforce_sandbox_visibility_boundaries() {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut dh = display.handle();
        let mut state = KylverState::new(
            dh.clone(),
            "kylver-ime-sandbox-test".to_owned(),
            CoreSize::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init state");

        // 1. Regular (non-sandboxed) client sees ALL THREE IME globals.
        let (reg_srv, reg_cli) = UnixStream::pair().expect("pair");
        let reg_server_client = dh
            .insert_client(reg_srv, Arc::new(ClientState::default()))
            .expect("insert regular client");
        let reg_conn = Connection::from_socket(reg_cli).expect("regular conn");
        let mut reg_q = reg_conn.new_event_queue::<GlobalsProbeClient>();
        let reg_qh = reg_q.handle();
        let _reg_registry = reg_conn.display().get_registry(&reg_qh, ());
        let mut reg_client = GlobalsProbeClient::default();
        pump_probe(
            &mut display,
            &mut state,
            &reg_conn,
            &mut reg_q,
            &mut reg_client,
        );

        assert!(
            reg_client.globals.contains("zwp_text_input_manager_v3"),
            "regular client must see zwp_text_input_manager_v3"
        );
        assert!(
            reg_client.globals.contains("zwp_input_method_manager_v2"),
            "regular client must see zwp_input_method_manager_v2"
        );
        assert!(
            reg_client
                .globals
                .contains("zwp_virtual_keyboard_manager_v1"),
            "regular client must see zwp_virtual_keyboard_manager_v1"
        );

        // 2. Sandboxed client (Flatpak/container via wp_security_context_v1) MUST see
        //    `zwp_text_input_manager_v3`, and MUST NOT see privileged IME/virtual-keyboard globals.
        let ctx = SecurityContext {
            sandbox_engine: Some("flatpak".to_owned()),
            app_id: Some("org.example.SandboxedEditor".to_owned()),
            instance_id: Some("inst-1".to_owned()),
            creator_client_id: reg_server_client.id(),
        };
        let (sbx_srv, sbx_cli) = UnixStream::pair().expect("pair");
        let _sbx_server_client = dh
            .insert_client(sbx_srv, Arc::new(ClientState::sandboxed(ctx)))
            .expect("insert sandboxed client");
        let sbx_conn = Connection::from_socket(sbx_cli).expect("sandboxed conn");
        let mut sbx_q = sbx_conn.new_event_queue::<GlobalsProbeClient>();
        let sbx_qh = sbx_q.handle();
        let _sbx_registry = sbx_conn.display().get_registry(&sbx_qh, ());
        let mut sbx_client = GlobalsProbeClient::default();
        pump_probe(
            &mut display,
            &mut state,
            &sbx_conn,
            &mut sbx_q,
            &mut sbx_client,
        );

        assert!(
            sbx_client.globals.contains("zwp_text_input_manager_v3"),
            "sandboxed client must still see zwp_text_input_manager_v3 for CJK typing"
        );
        assert!(
            !sbx_client.globals.contains("zwp_input_method_manager_v2"),
            "sandboxed client MUST NOT see zwp_input_method_manager_v2"
        );
        assert!(
            !sbx_client
                .globals
                .contains("zwp_virtual_keyboard_manager_v1"),
            "sandboxed client MUST NOT see zwp_virtual_keyboard_manager_v1"
        );
    }

    #[test]
    fn sync_text_input_focus_isolates_lock_screen_and_resolves_toplevel_geometry() {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut dh = display.handle();
        let mut state = KylverState::new(
            dh.clone(),
            "kylver-ime-focus-test".to_owned(),
            CoreSize::new(1440, 900),
            false,
            None,
            None,
            None,
        )
        .expect("init state");

        let (srv, cli) = UnixStream::pair().expect("pair");
        let _server_client = dh
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(cli).expect("conn");
        let mut q = conn.new_event_queue::<GlobalsProbeClient>();
        let qh = q.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut client = GlobalsProbeClient::default();
        pump_probe(&mut display, &mut state, &conn, &mut q, &mut client);

        let compositor = client.compositor.clone().expect("wl_compositor");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base");
        let seat = client.seat.clone().expect("wl_seat");
        let ti_mgr = client
            .text_input_mgr
            .clone()
            .expect("zwp_text_input_manager_v3");
        let _ti = ti_mgr.get_text_input(&seat, &qh, ());

        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let _toplevel = xdg_surface.get_toplevel(&qh, ());
        surface.commit();
        pump_probe(&mut display, &mut state, &conn, &mut q, &mut client);

        let win_id = *state.windows.keys().next().expect("managed toplevel");
        let server_surface = state
            .windows
            .get(&win_id)
            .and_then(crate::xwayland::ManagedWindow::wl_surface)
            .expect("server wl_surface");

        // 1. Parent geometry for managed toplevel matches its SSD-insetted content rect.
        let pose = state.visual_pose(win_id).expect("visual pose");
        let insets = crate::ssd_input::window_content_insets(
            &state,
            win_id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let expected_content = insets.content_rect(pose.rect);
        let resolved = state.parent_geometry(&server_surface);
        assert_eq!(resolved.loc.x, expected_content.x.round() as i32);
        assert_eq!(resolved.loc.y, expected_content.y.round() as i32);
        assert_eq!(resolved.size.w, expected_content.width.round() as i32);
        assert_eq!(resolved.size.h, expected_content.height.round() as i32);

        // 2. Simulate an active IME daemon so `sync_text_input_focus` emits wire `enter`/`leave`.
        state.ime.active_input_method_count = 1;
        // Clear any initial focus set by `WlSurface::enter` during toplevel mapping so we test
        // explicit `sync_text_input_focus` transitions cleanly.
        state.seat.text_input().set_focus(None);

        sync_text_input_focus(
            &mut state,
            Some(&FocusTarget::Wayland(server_surface.clone())),
        );
        assert_eq!(
            state.seat.text_input().focus().map(|s| s.id()),
            Some(server_surface.id())
        );
        pump_probe(&mut display, &mut state, &conn, &mut q, &mut client);
        assert_eq!(client.text_input_entered.len(), 1);

        // 3. Focusing a LockSurface clears text-input focus and sends `leave`.
        sync_text_input_focus(
            &mut state,
            Some(&FocusTarget::LockSurface(server_surface.clone())),
        );
        assert!(state.seat.text_input().focus().is_none());
        pump_probe(&mut display, &mut state, &conn, &mut q, &mut client);
        assert_eq!(client.text_input_left, 1);

        // 4. Focusing a ShellPanel sets text-input focus when unlocked and sends `enter`.
        sync_text_input_focus(
            &mut state,
            Some(&FocusTarget::ShellPanel(server_surface.clone())),
        );
        assert_eq!(
            state.seat.text_input().focus().map(|s| s.id()),
            Some(server_surface.id())
        );
        pump_probe(&mut display, &mut state, &conn, &mut q, &mut client);
        assert_eq!(client.text_input_entered.len(), 2);

        // 5. Locking the session forces text-input focus to `None` even if passed a Wayland target,
        //    and emits `leave` to the previously focused client.
        let _ = kylver_core::reduce(&mut state.core, Action::LockSession);
        assert!(state.core.is_locked());
        sync_text_input_focus(&mut state, Some(&FocusTarget::Wayland(server_surface)));
        assert!(
            state.seat.text_input().focus().is_none(),
            "text-input focus MUST be None while session is locked"
        );
        pump_probe(&mut display, &mut state, &conn, &mut q, &mut client);
        assert_eq!(client.text_input_left, 2);

        // 6. Hardware key routing while locked always falls through to compositor/lock handling.
        let routing = route_hardware_key_with_ime(
            &mut state,
            Keycode::new(38),
            KeyState::Pressed,
            SERIAL_COUNTER.next_serial(),
            100,
            |_, _, _| FilterResult::Intercept(42_u32),
        );
        assert_eq!(routing, ImeKeyRouting::Fallthrough(Some(42)));

        // 7. Hardware key routing during active virtual-keyboard dispatch always falls through.
        let _ = kylver_core::reduce(&mut state.core, Action::SessionUnlocked);
        {
            let _vk_guard = state.ime.enter_virtual_keyboard_dispatch();
            let vk_routing = route_hardware_key_with_ime(
                &mut state,
                Keycode::new(38),
                KeyState::Pressed,
                SERIAL_COUNTER.next_serial(),
                120,
                |_, _, _| FilterResult::Intercept(99_u32),
            );
            assert_eq!(vk_routing, ImeKeyRouting::Fallthrough(Some(99)));
        }
    }

    #[test]
    fn parent_geometry_resolves_shell_panel_and_subsurface_offsets() {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut dh = display.handle();
        let mut state = KylverState::new(
            dh.clone(),
            "kylver-ime-parent-geo-test".to_owned(),
            CoreSize::new(1440, 900),
            false,
            None,
            None,
            None,
        )
        .expect("init state");

        // Connect a trusted shell client that can create both an xdg_toplevel (+ subsurface)
        // and a privileged `kylver_shell_panel_v1`.
        let (srv, cli) = UnixStream::pair().expect("pair");
        let _server_client = dh
            .insert_client(srv, Arc::new(ClientState::trusted_shell()))
            .expect("insert trusted shell client");
        let conn = Connection::from_socket(cli).expect("conn");
        let mut q = conn.new_event_queue::<GlobalsProbeClient>();
        let qh = q.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut client = GlobalsProbeClient::default();
        pump_probe(&mut display, &mut state, &conn, &mut q, &mut client);

        let compositor = client.compositor.clone().expect("wl_compositor");
        let subcompositor = client.subcompositor.clone().expect("wl_subcompositor");
        let wm_base = client.wm_base.clone().expect("xdg_wm_base");
        let shell_mgr = client.shell_mgr.clone().expect("kylver_shell_manager_v1");

        // 1. Create a `kylver_shell_panel_v1` Launcher panel at (120, 48, 600, 420).
        let panel_surface = compositor.create_surface(&qh, ());
        let panel = shell_mgr.create_panel(
            &panel_surface,
            None,
            ClientPanelRole::Launcher,
            ClientPanelLayer::Overlay,
            "launcher:ime-test".to_owned(),
            &qh,
            (),
        );
        panel.set_geometry(120, 48, 600, 420);
        panel.set_visible(1);
        panel_surface.commit();

        // 2. Create a managed `xdg_toplevel` with a child `wl_subsurface` offset by (24, 16).
        let top_surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&top_surface, &qh, ());
        let _toplevel = xdg_surface.get_toplevel(&qh, ());
        let sub_surface = compositor.create_surface(&qh, ());
        let subsurface = subcompositor.get_subsurface(&sub_surface, &top_surface, &qh, ());
        subsurface.set_position(24, 16);
        sub_surface.commit();
        top_surface.commit();

        pump_probe(&mut display, &mut state, &conn, &mut q, &mut client);

        // Verify `parent_geometry` for `kylver_shell_panel_v1`.
        let server_panel_surface = state
            .shell
            .panels()
            .find(|p| p.panel_key == "launcher:ime-test")
            .map(|p| p.surface.clone())
            .expect("registered shell panel");
        assert_eq!(
            state.parent_geometry(&server_panel_surface),
            Rectangle::new((120, 48).into(), (600, 420).into()),
            "IME parent_geometry must return exact output-local geometry for kylver_shell_panel_v1"
        );

        // Verify `parent_geometry` accumulates subsurface offsets on top of the toplevel's SSD
        // content rect.
        let win_id = *state.windows.keys().next().expect("managed toplevel");
        let server_top_surface = state
            .windows
            .get(&win_id)
            .and_then(crate::xwayland::ManagedWindow::wl_surface)
            .expect("server toplevel surface");
        let top_geo = state.parent_geometry(&server_top_surface);

        let mut server_child: Option<
            smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
        > = None;
        smithay::wayland::compositor::with_surface_tree_downward(
            &server_top_surface,
            (),
            |surf, _, ()| {
                if surf.id() != server_top_surface.id() && server_child.is_none() {
                    server_child = Some(surf.clone());
                }
                smithay::wayland::compositor::TraversalAction::DoChildren(())
            },
            |_, _, ()| {},
            |_, _, ()| true,
        );
        let server_child = server_child.expect("child subsurface registered");
        let child_geo = state.parent_geometry(&server_child);
        assert_eq!(child_geo.loc.x, top_geo.loc.x + 24);
        assert_eq!(child_geo.loc.y, top_geo.loc.y + 16);
    }

    // -----------------------------------------------------------------------
    // Raw Wayland wire test helpers for live zwp_input_method_v2,
    // zwp_virtual_keyboard_v1, and malformed WEnum zwp_text_input_v3 frames
    // -----------------------------------------------------------------------

    fn wl_msg_u32s(obj_id: u32, opcode: u16, words: &[u32]) -> Vec<u8> {
        let byte_len = u16::try_from(8 + words.len() * 4).expect("wire msg length fits u16");
        let mut buf = Vec::with_capacity(usize::from(byte_len));
        buf.extend_from_slice(&obj_id.to_ne_bytes());
        buf.extend_from_slice(&((u32::from(byte_len) << 16) | u32::from(opcode)).to_ne_bytes());
        for &w in words {
            buf.extend_from_slice(&w.to_ne_bytes());
        }
        buf
    }

    fn wl_encode_string(out: &mut Vec<u32>, s: &str) {
        let bytes = s.as_bytes();
        let len_with_nul = u32::try_from(bytes.len() + 1).expect("wire string len fits u32");
        out.push(len_with_nul);
        let padded_words = (bytes.len() + 1).div_ceil(4);
        let mut padded = vec![0_u8; padded_words * 4];
        padded[..bytes.len()].copy_from_slice(bytes);
        for &chunk in padded.as_chunks::<4>().0 {
            out.push(u32::from_ne_bytes(chunk));
        }
    }

    fn wl_bind_msg(
        registry_id: u32,
        name: u32,
        interface: &str,
        version: u32,
        new_id: u32,
    ) -> Vec<u8> {
        let mut words = vec![name];
        wl_encode_string(&mut words, interface);
        words.push(version);
        words.push(new_id);
        wl_msg_u32s(registry_id, 0, &words)
    }

    fn drain_raw_events(stream: &mut UnixStream) -> Vec<(u32, u16, Vec<u8>)> {
        use std::io::Read;

        let _ = stream.set_nonblocking(true);
        let mut raw = Vec::new();
        let mut chunk = [0_u8; 4096];
        loop {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => raw.extend_from_slice(&chunk[..n]),
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
        let mut events = Vec::new();
        let mut off = 0;
        while off + 8 <= raw.len() {
            let obj_id = u32::from_ne_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]]);
            let size_op =
                u32::from_ne_bytes([raw[off + 4], raw[off + 5], raw[off + 6], raw[off + 7]]);
            let size = (size_op >> 16) as usize;
            let opcode = (size_op & 0xffff) as u16;
            if size < 8 || off + size > raw.len() {
                break;
            }
            events.push((obj_id, opcode, raw[off + 8..off + size].to_vec()));
            off += size;
        }
        events
    }

    fn parse_registry_globals(
        events: &[(u32, u16, Vec<u8>)],
        registry_id: u32,
    ) -> std::collections::HashMap<String, (u32, u32)> {
        let mut map = std::collections::HashMap::new();
        for (obj_id, opcode, payload) in events {
            if *obj_id != registry_id || *opcode != 0 || payload.len() < 8 {
                continue;
            }
            let name = u32::from_ne_bytes([payload[0], payload[1], payload[2], payload[3]]);
            let str_len =
                u32::from_ne_bytes([payload[4], payload[5], payload[6], payload[7]]) as usize;
            if str_len == 0 || 8 + str_len > payload.len() {
                continue;
            }
            let iface = String::from_utf8_lossy(&payload[8..8 + str_len - 1]).into_owned();
            let padded_len = str_len.div_ceil(4) * 4;
            let ver_off = 8 + padded_len;
            if ver_off + 4 > payload.len() {
                continue;
            }
            let version = u32::from_ne_bytes([
                payload[ver_off],
                payload[ver_off + 1],
                payload[ver_off + 2],
                payload[ver_off + 3],
            ]);
            map.insert(iface, (name, version));
        }
        map
    }

    fn raw_write_and_dispatch(
        stream: &mut UnixStream,
        bytes: &[u8],
        display: &mut Display<KylverState>,
        state: &mut KylverState,
    ) {
        use std::io::Write;
        stream.set_nonblocking(false).expect("blocking write");
        stream
            .write_all(bytes)
            .expect("write raw wayland wire bytes");
        display.dispatch_clients(state).expect("dispatch server");
        display.flush_clients().expect("flush server");
    }

    #[test]
    fn client_lacking_client_state_is_denied_privileged_ime_and_vk_globals() {
        use smithay::reexports::wayland_server::backend::ClientData;

        struct ForeignClientData;
        impl ClientData for ForeignClientData {}

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut dh = display.handle();
        let mut state = KylverState::new(
            dh.clone(),
            "kylver-ime-foreign-client".to_owned(),
            CoreSize::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init state");

        let (srv, cli) = UnixStream::pair().expect("pair");
        let _foreign = dh
            .insert_client(srv, Arc::new(ForeignClientData))
            .expect("insert foreign client");
        let conn = Connection::from_socket(cli).expect("conn");
        let mut q = conn.new_event_queue::<GlobalsProbeClient>();
        let qh = q.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut client = GlobalsProbeClient::default();
        pump_probe(&mut display, &mut state, &conn, &mut q, &mut client);

        assert!(
            client.globals.contains("zwp_text_input_manager_v3"),
            "zwp_text_input_manager_v3 remains visible to non-privileged clients"
        );
        assert!(
            !client.globals.contains("zwp_input_method_manager_v2"),
            "client lacking ClientState MUST NOT see zwp_input_method_manager_v2"
        );
        assert!(
            !client.globals.contains("zwp_virtual_keyboard_manager_v1"),
            "client lacking ClientState MUST NOT see zwp_virtual_keyboard_manager_v1"
        );
    }

    #[test]
    fn live_ime_and_virtual_keyboard_requests_are_isolated_while_locked_and_duplicate_im_rejected()
    {
        use std::os::fd::AsFd;

        use rustix::{
            fs::{MemfdFlags, memfd_create},
            io::IoSlice,
            net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg},
        };

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut dh = display.handle();
        let mut state = KylverState::new(
            dh.clone(),
            "kylver-ime-lock-wire-test".to_owned(),
            CoreSize::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init state");

        // Connect raw privileged IME/VK client #1.
        let (srv1, mut cli1) = UnixStream::pair().expect("pair 1");
        let _c1 = dh
            .insert_client(srv1, Arc::new(ClientState::default()))
            .expect("insert client 1");
        raw_write_and_dispatch(
            &mut cli1,
            &wl_msg_u32s(1, 1, &[2]),
            &mut display,
            &mut state,
        );
        let events1 = drain_raw_events(&mut cli1);
        let globals = parse_registry_globals(&events1, 2);

        let (seat_name, _) = *globals.get("wl_seat").expect("wl_seat global");
        let (comp_name, _) = *globals.get("wl_compositor").expect("wl_compositor global");
        let (im_mgr_name, _) = *globals
            .get("zwp_input_method_manager_v2")
            .expect("zwp_input_method_manager_v2 global");
        let (vk_mgr_name, _) = *globals
            .get("zwp_virtual_keyboard_manager_v1")
            .expect("zwp_virtual_keyboard_manager_v1 global");

        // Bind seat (3), compositor (4), im_mgr (5), vk_mgr (6), create surface (7),
        // get_input_method (8), create_virtual_keyboard (9).
        let mut setup = Vec::new();
        setup.extend_from_slice(&wl_bind_msg(2, seat_name, "wl_seat", 7, 3));
        setup.extend_from_slice(&wl_bind_msg(2, comp_name, "wl_compositor", 6, 4));
        setup.extend_from_slice(&wl_bind_msg(
            2,
            im_mgr_name,
            "zwp_input_method_manager_v2",
            1,
            5,
        ));
        setup.extend_from_slice(&wl_bind_msg(
            2,
            vk_mgr_name,
            "zwp_virtual_keyboard_manager_v1",
            1,
            6,
        ));
        setup.extend_from_slice(&wl_msg_u32s(4, 0, &[7])); // wl_compositor.create_surface(7)
        setup.extend_from_slice(&wl_msg_u32s(5, 0, &[3, 8])); // get_input_method(seat=3, id=8)
        setup.extend_from_slice(&wl_msg_u32s(6, 0, &[3, 9])); // create_virtual_keyboard(seat=3, id=9)
        raw_write_and_dispatch(&mut cli1, &setup, &mut display, &mut state);
        let _ = drain_raw_events(&mut cli1);
        assert!(state.ime.has_input_method());

        // Duplicate `get_input_method` from client #2 MUST receive `unavailable` (opcode 6 on
        // `zwp_input_method_v2`) without disrupting client #1.
        let (srv2, mut cli2) = UnixStream::pair().expect("pair 2");
        let _c2 = dh
            .insert_client(srv2, Arc::new(ClientState::default()))
            .expect("insert client 2");
        let mut dup = Vec::new();
        dup.extend_from_slice(&wl_msg_u32s(1, 1, &[2]));
        dup.extend_from_slice(&wl_bind_msg(2, seat_name, "wl_seat", 7, 3));
        dup.extend_from_slice(&wl_bind_msg(
            2,
            im_mgr_name,
            "zwp_input_method_manager_v2",
            1,
            4,
        ));
        dup.extend_from_slice(&wl_msg_u32s(4, 0, &[3, 5])); // duplicate get_input_method(3, 5)
        raw_write_and_dispatch(&mut cli2, &dup, &mut display, &mut state);
        let dup_events = drain_raw_events(&mut cli2);
        assert!(
            dup_events.iter().any(|(id, op, _)| *id == 5 && *op == 6),
            "duplicate zwp_input_method_v2 must receive `unavailable` event (opcode 6)"
        );
        assert!(
            state.ime.has_input_method(),
            "primary active IME must remain active after duplicate rejection"
        );

        // Lock the session and send EVERY privileged IME & virtual-keyboard request over the wire.
        let _ = kylver_core::reduce(&mut state.core, Action::LockSession);
        assert!(state.core.is_locked());

        let mut locked_im_reqs = Vec::new();
        let mut commit_str_words = Vec::new();
        wl_encode_string(&mut commit_str_words, "injected-secret");
        locked_im_reqs.extend_from_slice(&wl_msg_u32s(8, 0, &commit_str_words)); // commit_string
        let mut preedit_words = Vec::new();
        wl_encode_string(&mut preedit_words, "pre");
        preedit_words.extend_from_slice(&[0, 3]);
        locked_im_reqs.extend_from_slice(&wl_msg_u32s(8, 1, &preedit_words)); // set_preedit_string
        locked_im_reqs.extend_from_slice(&wl_msg_u32s(8, 3, &[0])); // commit
        locked_im_reqs.extend_from_slice(&wl_msg_u32s(8, 4, &[10, 7])); // get_input_popup_surface(10, 7)
        locked_im_reqs.extend_from_slice(&wl_msg_u32s(8, 5, &[11])); // grab_keyboard(11)
        // Release the inert grab (opcode 0) and destroy the inert popup (opcode 0) to confirm no crash.
        locked_im_reqs.extend_from_slice(&wl_msg_u32s(11, 0, &[]));
        locked_im_reqs.extend_from_slice(&wl_msg_u32s(10, 0, &[]));
        raw_write_and_dispatch(&mut cli1, &locked_im_reqs, &mut display, &mut state);
        let grab_reply = drain_raw_events(&mut cli1);

        assert!(
            !super::has_ime_keyboard_grab(&state),
            "grab_keyboard while locked MUST NOT install InputMethodKeyboardGrab"
        );
        assert!(
            state.ime.popups().is_empty(),
            "get_input_popup_surface while locked MUST NOT register an IME popup"
        );
        assert!(
            !grab_reply.iter().any(|(id, _, _)| *id == 11),
            "inert locked grab_keyboard MUST NOT emit keymap/modifiers/repeat_info events"
        );

        // Send `zwp_virtual_keyboard_v1.keymap(format=1, fd, size=4)`, `key`, and `modifiers`
        // while locked: all MUST be dropped cleanly without error or panic.
        let keymap_fd = memfd_create(c"vk-lock-test", MemfdFlags::CLOEXEC).expect("memfd");
        let keymap_msg = wl_msg_u32s(9, 0, &[1, 4]); // keymap(format=1, size=4) + fd via SCM_RIGHTS
        let fds = [keymap_fd.as_fd()];
        let mut cmsg_space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut cmsg = SendAncillaryBuffer::new(&mut cmsg_space);
        assert!(cmsg.push(SendAncillaryMessage::ScmRights(&fds)));
        cli1.set_nonblocking(false).expect("blocking");
        sendmsg(
            cli1.as_fd(),
            &[IoSlice::new(&keymap_msg)],
            &mut cmsg,
            SendFlags::empty(),
        )
        .expect("sendmsg keymap with fd");

        let mut vk_reqs = Vec::new();
        vk_reqs.extend_from_slice(&wl_msg_u32s(9, 1, &[100, 30, 1])); // key
        vk_reqs.extend_from_slice(&wl_msg_u32s(9, 2, &[1, 0, 0, 0])); // modifiers
        raw_write_and_dispatch(&mut cli1, &vk_reqs, &mut display, &mut state);
        let vk_events = drain_raw_events(&mut cli1);
        assert!(
            !vk_events.iter().any(|(id, op, _)| *id == 1 && *op == 0),
            "locked virtual keyboard key/modifiers/keymap must be dropped without wl_display.error"
        );
    }

    #[test]
    fn sandboxed_text_input_unknown_wire_enums_do_not_panic_compositor() {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut dh = display.handle();
        let mut state = KylverState::new(
            dh.clone(),
            "kylver-ime-wenum-dos-test".to_owned(),
            CoreSize::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init state");

        // 1. Bind a privileged IME daemon so `TextInputManagerState` actually processes requests.
        let (im_srv, mut im_cli) = UnixStream::pair().expect("im pair");
        let im_server_client = dh
            .insert_client(im_srv, Arc::new(ClientState::default()))
            .expect("insert im client");
        raw_write_and_dispatch(
            &mut im_cli,
            &wl_msg_u32s(1, 1, &[2]),
            &mut display,
            &mut state,
        );
        let im_globals = parse_registry_globals(&drain_raw_events(&mut im_cli), 2);
        let (seat_name, _) = *im_globals.get("wl_seat").expect("wl_seat");
        let (im_mgr_name, _) = *im_globals
            .get("zwp_input_method_manager_v2")
            .expect("im_mgr");
        let mut im_setup = Vec::new();
        im_setup.extend_from_slice(&wl_bind_msg(2, seat_name, "wl_seat", 7, 3));
        im_setup.extend_from_slice(&wl_bind_msg(
            2,
            im_mgr_name,
            "zwp_input_method_manager_v2",
            1,
            4,
        ));
        im_setup.extend_from_slice(&wl_msg_u32s(4, 0, &[3, 5])); // get_input_method(seat=3, id=5)
        raw_write_and_dispatch(&mut im_cli, &im_setup, &mut display, &mut state);

        // 2. Connect a sandboxed client, map an xdg_toplevel so its surface has text-input focus,
        //    and send malformed `WEnum::Unknown(999)` values to `set_text_change_cause` and
        //    `set_content_type`.
        let ctx = SecurityContext {
            sandbox_engine: Some("flatpak".to_owned()),
            app_id: Some("org.evil.Sandboxed".to_owned()),
            instance_id: Some("inst-dos".to_owned()),
            creator_client_id: im_server_client.id(),
        };
        let (sbx_srv, mut sbx_cli) = UnixStream::pair().expect("sbx pair");
        let _sbx = dh
            .insert_client(sbx_srv, Arc::new(ClientState::sandboxed(ctx)))
            .expect("insert sandboxed client");
        raw_write_and_dispatch(
            &mut sbx_cli,
            &wl_msg_u32s(1, 1, &[2]),
            &mut display,
            &mut state,
        );
        let sbx_globals = parse_registry_globals(&drain_raw_events(&mut sbx_cli), 2);
        let (comp_name, _) = *sbx_globals.get("wl_compositor").expect("wl_compositor");
        let (wm_name, _) = *sbx_globals.get("xdg_wm_base").expect("xdg_wm_base");
        let (ti_mgr_name, _) = *sbx_globals
            .get("zwp_text_input_manager_v3")
            .expect("zwp_text_input_manager_v3");

        let mut sbx_setup = Vec::new();
        sbx_setup.extend_from_slice(&wl_bind_msg(2, seat_name, "wl_seat", 7, 3));
        sbx_setup.extend_from_slice(&wl_bind_msg(2, comp_name, "wl_compositor", 6, 4));
        sbx_setup.extend_from_slice(&wl_bind_msg(2, wm_name, "xdg_wm_base", 6, 5));
        sbx_setup.extend_from_slice(&wl_bind_msg(
            2,
            ti_mgr_name,
            "zwp_text_input_manager_v3",
            1,
            6,
        ));
        sbx_setup.extend_from_slice(&wl_msg_u32s(4, 0, &[7])); // create_surface(7)
        sbx_setup.extend_from_slice(&wl_msg_u32s(5, 2, &[8, 7])); // get_xdg_surface(8, 7)
        sbx_setup.extend_from_slice(&wl_msg_u32s(8, 1, &[9])); // get_toplevel(9)
        sbx_setup.extend_from_slice(&wl_msg_u32s(7, 6, &[])); // wl_surface.commit
        sbx_setup.extend_from_slice(&wl_msg_u32s(6, 1, &[10, 3])); // get_text_input(10, seat=3)
        raw_write_and_dispatch(&mut sbx_cli, &sbx_setup, &mut display, &mut state);

        // Focus the sandboxed surface explicitly so Smithay enters `TextInputManagerState::request`.
        let win_id = *state.windows.keys().next().expect("sandboxed toplevel");
        let sbx_surface = state
            .windows
            .get(&win_id)
            .and_then(crate::xwayland::ManagedWindow::wl_surface)
            .expect("sandboxed surface");
        sync_text_input_focus(&mut state, Some(&FocusTarget::Wayland(sbx_surface)));

        // Send `enable`, `set_text_change_cause(999)`, `set_content_type(999, 999)`, and `commit`.
        let mut evil = Vec::new();
        evil.extend_from_slice(&wl_msg_u32s(10, 1, &[])); // enable
        evil.extend_from_slice(&wl_msg_u32s(10, 4, &[999])); // set_text_change_cause(Unknown(999))
        evil.extend_from_slice(&wl_msg_u32s(10, 5, &[999, 999])); // set_content_type(Unknown(999), Unknown(999))
        evil.extend_from_slice(&wl_msg_u32s(10, 7, &[])); // commit
        raw_write_and_dispatch(&mut sbx_cli, &evil, &mut display, &mut state);

        assert!(
            state.ime.has_input_method(),
            "compositor must survive unknown WEnum values from sandboxed zwp_text_input_v3 clients"
        );
    }

    #[test]
    fn ime_popup_surface_destroy_prunes_tracked_popups_and_marks_redraw() {
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut dh = display.handle();
        let mut state = KylverState::new(
            dh.clone(),
            "kylver-ime-popup-destroy-test".to_owned(),
            CoreSize::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init state");

        // Create a focused client toplevel first so the IME popup has a parent surface.
        let (app_srv, app_cli) = UnixStream::pair().expect("app pair");
        let _app = dh
            .insert_client(app_srv, Arc::new(ClientState::default()))
            .expect("insert app");
        let app_conn = Connection::from_socket(app_cli).expect("app conn");
        let mut app_q = app_conn.new_event_queue::<GlobalsProbeClient>();
        let app_qh = app_q.handle();
        let _app_reg = app_conn.display().get_registry(&app_qh, ());
        let mut app_client = GlobalsProbeClient::default();
        pump_probe(
            &mut display,
            &mut state,
            &app_conn,
            &mut app_q,
            &mut app_client,
        );
        let app_surf = app_client
            .compositor
            .as_ref()
            .expect("comp")
            .create_surface(&app_qh, ());
        let app_xdg = app_client
            .wm_base
            .as_ref()
            .expect("wm_base")
            .get_xdg_surface(&app_surf, &app_qh, ());
        let _app_top = app_xdg.get_toplevel(&app_qh, ());
        app_surf.commit();
        pump_probe(
            &mut display,
            &mut state,
            &app_conn,
            &mut app_q,
            &mut app_client,
        );

        let win_id = *state.windows.keys().next().expect("app window");
        let server_app_surf = state
            .windows
            .get(&win_id)
            .and_then(crate::xwayland::ManagedWindow::wl_surface)
            .expect("server app surface");
        sync_text_input_focus(&mut state, Some(&FocusTarget::Wayland(server_app_surf)));

        // Connect raw IME daemon, create a popup surface, verify it is tracked, then destroy it.
        let (im_srv, mut im_cli) = UnixStream::pair().expect("im pair");
        let _im = dh
            .insert_client(im_srv, Arc::new(ClientState::default()))
            .expect("insert im");
        raw_write_and_dispatch(
            &mut im_cli,
            &wl_msg_u32s(1, 1, &[2]),
            &mut display,
            &mut state,
        );
        let globals = parse_registry_globals(&drain_raw_events(&mut im_cli), 2);
        let (seat_name, _) = *globals.get("wl_seat").expect("wl_seat");
        let (comp_name, _) = *globals.get("wl_compositor").expect("wl_compositor");
        let (im_mgr_name, _) = *globals.get("zwp_input_method_manager_v2").expect("im_mgr");

        let mut create_popup = Vec::new();
        create_popup.extend_from_slice(&wl_bind_msg(2, seat_name, "wl_seat", 7, 3));
        create_popup.extend_from_slice(&wl_bind_msg(2, comp_name, "wl_compositor", 6, 4));
        create_popup.extend_from_slice(&wl_bind_msg(
            2,
            im_mgr_name,
            "zwp_input_method_manager_v2",
            1,
            5,
        ));
        create_popup.extend_from_slice(&wl_msg_u32s(4, 0, &[6])); // create_surface(6)
        create_popup.extend_from_slice(&wl_msg_u32s(5, 0, &[3, 7])); // get_input_method(3, 7)
        create_popup.extend_from_slice(&wl_msg_u32s(7, 4, &[8, 6])); // get_input_popup_surface(8, 6)
        raw_write_and_dispatch(&mut im_cli, &create_popup, &mut display, &mut state);

        assert_eq!(
            state.ime.popups().len(),
            1,
            "get_input_popup_surface must register popup in ImeState"
        );

        state.needs_redraw = false;
        raw_write_and_dispatch(
            &mut im_cli,
            &wl_msg_u32s(8, 0, &[]),
            &mut display,
            &mut state,
        );
        assert!(
            state.ime.popups().is_empty(),
            "zwp_input_popup_surface_v2::destroy must prune state.ime.popups"
        );
        assert!(
            state.needs_redraw,
            "zwp_input_popup_surface_v2::destroy must set state.needs_redraw = true"
        );
    }

    #[test]
    fn resolve_parent_geometry_translates_second_output_to_output_local_coordinates() {
        use kylver_protocol::ipc::OutputSummary;

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut dh = display.handle();
        let mut state = KylverState::new(
            dh.clone(),
            "kylver-ime-multi-output-test".to_owned(),
            CoreSize::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .expect("init state");

        let out2 = state.add_output(OutputSummary {
            name: "DP-2".to_owned(),
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            scale_120: 120,
            x: 1920,
            y: 0,
            ..OutputSummary::default()
        });
        state.dispatch(Action::FocusOutput { id: out2 });
        assert_eq!(state.core.focused_output(), out2);

        let (srv, cli) = UnixStream::pair().expect("pair");
        let _c = dh
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(cli).expect("conn");
        let mut q = conn.new_event_queue::<GlobalsProbeClient>();
        let qh = q.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut client = GlobalsProbeClient::default();
        pump_probe(&mut display, &mut state, &conn, &mut q, &mut client);

        let surf = client
            .compositor
            .as_ref()
            .expect("comp")
            .create_surface(&qh, ());
        let xdg = client
            .wm_base
            .as_ref()
            .expect("wm")
            .get_xdg_surface(&surf, &qh, ());
        let _top = xdg.get_toplevel(&qh, ());
        surf.commit();
        pump_probe(&mut display, &mut state, &conn, &mut q, &mut client);

        let win_id = *state.windows.keys().next().expect("second-output window");
        assert_eq!(state.core.output_for_window(win_id), Some(out2));
        let server_surf = state
            .windows
            .get(&win_id)
            .and_then(crate::xwayland::ManagedWindow::wl_surface)
            .expect("server surface");

        let pose = state.visual_pose(win_id).expect("pose");
        let insets = crate::ssd_input::window_content_insets(
            &state,
            win_id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let global_content = insets.content_rect(pose.rect);
        assert!(
            global_content.x >= 1920.0,
            "window on DP-2 should have global X >= 1920, got {}",
            global_content.x
        );

        let (local_rect, resolved_out) = super::resolve_parent_geometry(&state, &server_surf);
        assert_eq!(resolved_out, out2);
        assert_eq!(local_rect.loc.x, (global_content.x - 1920.0).round() as i32);
        assert_eq!(local_rect.loc.y, global_content.y.round() as i32);
    }

    #[test]
    fn xf86_hardware_keys_bypass_active_ime_keyboard_grab_and_dispatch_to_shell() {
        use kylver_protocol::wayland::client::kylver_shell_manager_v1::{
            Event as ShellManagerEvent, KylverShellManagerV1 as ClientShellManager,
        };
        use smithay::backend::input::{KeyState, Keycode};
        use std::path::PathBuf;

        // 1. Unit-check all 13 audio/media/brightness XF86 keysyms in `should_bypass_ime_grab`.
        let plain = ModifiersState::default();
        for raw_key in [
            xkb::keysyms::KEY_XF86AudioRaiseVolume,
            xkb::keysyms::KEY_XF86AudioLowerVolume,
            xkb::keysyms::KEY_XF86AudioMute,
            xkb::keysyms::KEY_XF86AudioMicMute,
            xkb::keysyms::KEY_XF86AudioPlay,
            xkb::keysyms::KEY_XF86AudioPause,
            xkb::keysyms::KEY_XF86AudioNext,
            xkb::keysyms::KEY_XF86AudioPrev,
            xkb::keysyms::KEY_XF86AudioStop,
            xkb::keysyms::KEY_XF86MonBrightnessUp,
            xkb::keysyms::KEY_XF86MonBrightnessDown,
            xkb::keysyms::KEY_XF86KbdBrightnessUp,
            xkb::keysyms::KEY_XF86KbdBrightnessDown,
        ] {
            assert!(
                should_bypass_ime_grab(&plain, Keysym::from(raw_key), false, false, false),
                "XF86 hardware key {raw_key:#x} must bypass active IME keyboard grab"
            );
        }

        // 2. Live Wayland test: active `zwp_input_method_v2.grab_keyboard` + trusted `kylver-shell`.
        #[derive(Default)]
        struct ShellCmdProbe {
            manager: Option<ClientShellManager>,
            commands: Vec<(u32, String, String, String)>,
        }

        impl wayland_client::Dispatch<wl_registry::WlRegistry, ()> for ShellCmdProbe {
            fn event(
                state: &mut Self,
                registry: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                    && interface == "kylver_shell_manager_v1"
                {
                    state.manager = Some(registry.bind::<ClientShellManager, _, _>(
                        name,
                        version.min(5),
                        qh,
                        (),
                    ));
                }
            }
        }

        impl wayland_client::Dispatch<ClientShellManager, ()> for ShellCmdProbe {
            fn event(
                state: &mut Self,
                _: &ClientShellManager,
                event: ShellManagerEvent,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let ShellManagerEvent::ShellCommand {
                    seq,
                    target,
                    action,
                    args_json,
                } = event
                {
                    state.commands.push((seq, target, action, args_json));
                }
            }
        }

        let workflows_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../workflows");
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut dh = display.handle();
        let mut state = KylverState::new(
            dh.clone(),
            "kylver-ime-xf86-bypass-test".to_owned(),
            CoreSize::new(1280, 720),
            false,
            None,
            Some(&workflows_root),
            None,
        )
        .expect("init state");
        state.headless_mode = true;

        // Connect a trusted shell client to receive `shell_command`.
        let (shell_srv, shell_cli) = UnixStream::pair().expect("shell socket pair");
        let _shell_client = dh
            .insert_client(shell_srv, Arc::new(ClientState::trusted_shell()))
            .expect("insert trusted shell");
        let shell_conn = Connection::from_socket(shell_cli).expect("connect shell");
        let mut shell_queue = shell_conn.new_event_queue::<ShellCmdProbe>();
        let shell_qh = shell_queue.handle();
        let mut shell_probe = ShellCmdProbe::default();
        let _reg = shell_conn.display().get_registry(&shell_qh, ());
        for _ in 0..4 {
            let _ = shell_conn.flush();
            display.dispatch_clients(&mut state).expect("dispatch");
            display.flush_clients().expect("flush");
            if let Some(guard) = shell_queue.prepare_read() {
                let _ = guard.read();
            }
            shell_queue
                .dispatch_pending(&mut shell_probe)
                .expect("dispatch shell probe");
        }
        assert!(shell_probe.manager.is_some(), "shell manager must bind");

        // Connect an unsandboxed IME client and install an active `grab_keyboard`.
        let (ime_srv, mut ime_cli) = UnixStream::pair().expect("ime socket pair");
        let _ime_client = dh
            .insert_client(ime_srv, Arc::new(ClientState::default()))
            .expect("insert ime client");
        let get_reg = wl_msg_u32s(1, 1, &[2]);
        raw_write_and_dispatch(&mut ime_cli, &get_reg, &mut display, &mut state);
        let globals = parse_registry_globals(&drain_raw_events(&mut ime_cli), 2);
        let (seat_name, _) = *globals.get("wl_seat").expect("wl_seat");
        let (im_mgr_name, _) = *globals
            .get("zwp_input_method_manager_v2")
            .expect("zwp_input_method_manager_v2");

        let mut setup = Vec::new();
        setup.extend_from_slice(&wl_bind_msg(2, seat_name, "wl_seat", 7, 3));
        setup.extend_from_slice(&wl_bind_msg(
            2,
            im_mgr_name,
            "zwp_input_method_manager_v2",
            1,
            4,
        ));
        setup.extend_from_slice(&wl_msg_u32s(4, 0, &[3, 5])); // get_input_method(seat=3, id=5)
        setup.extend_from_slice(&wl_msg_u32s(5, 5, &[6])); // grab_keyboard(id=6)
        raw_write_and_dispatch(&mut ime_cli, &setup, &mut display, &mut state);
        let _ = drain_raw_events(&mut ime_cli);
        assert!(
            super::has_ime_keyboard_grab(&state),
            "IME keyboard grab must be active before XF86 key injection"
        );

        // Press plain 'a' (evdev 30 -> XKB 38): must go to IME grab (not shell).
        state.handle_key_event(Keycode::new(30 + 8), KeyState::Pressed, 10);
        state.handle_key_event(Keycode::new(30 + 8), KeyState::Released, 11);

        // Press unmodified XF86AudioRaiseVolume (evdev 115 -> XKB 123) and
        // XF86MonBrightnessUp (evdev 225 -> XKB 233): must bypass IME grab & dispatch to shell!
        state.handle_key_event(Keycode::new(115 + 8), KeyState::Pressed, 20);
        state.handle_key_event(Keycode::new(115 + 8), KeyState::Released, 21);
        state.handle_key_event(Keycode::new(225 + 8), KeyState::Pressed, 22);
        state.handle_key_event(Keycode::new(225 + 8), KeyState::Released, 23);

        for _ in 0..4 {
            let _ = shell_conn.flush();
            display.dispatch_clients(&mut state).expect("dispatch");
            display.flush_clients().expect("flush");
            if let Some(guard) = shell_queue.prepare_read() {
                let _ = guard.read();
            }
            shell_queue
                .dispatch_pending(&mut shell_probe)
                .expect("dispatch shell probe");
        }
        assert_eq!(
            shell_probe.commands,
            vec![
                (
                    0,
                    "audio".to_owned(),
                    "volume-step".to_owned(),
                    "[5]".to_owned()
                ),
                (
                    0,
                    "brightness".to_owned(),
                    "display-step".to_owned(),
                    "[5]".to_owned()
                ),
            ],
            "unmodified XF86AudioRaiseVolume and XF86MonBrightnessUp must bypass active IME grab"
        );
    }
}
