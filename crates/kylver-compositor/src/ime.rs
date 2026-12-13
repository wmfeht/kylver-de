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

use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
};

use kylver_core::OutputId;
use smithay::{
    backend::input::{KeyState, Keycode},
    desktop::{PopupKind, PopupManager, find_popup_root_surface},
    input::keyboard::{FilterResult, Keysym, KeysymHandle, ModifiersState, xkb},
    reexports::{
        wayland_protocols::wp::text_input::zv3::server::{
            zwp_text_input_manager_v3::ZwpTextInputManagerV3,
            zwp_text_input_v3::{self, ZwpTextInputV3},
        },
        wayland_protocols_misc::{
            zwp_input_method_v2::server::{
                zwp_input_method_keyboard_grab_v2::ZwpInputMethodKeyboardGrabV2,
                zwp_input_method_manager_v2::{self, ZwpInputMethodManagerV2},
                zwp_input_method_v2::{self, ZwpInputMethodV2},
                zwp_input_popup_surface_v2::ZwpInputPopupSurfaceV2,
            },
            zwp_virtual_keyboard_v1::server::{
                zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
                zwp_virtual_keyboard_v1::{self, ZwpVirtualKeyboardV1},
            },
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, Resource,
            backend::{ClientId, ObjectId},
            delegate_dispatch, delegate_global_dispatch,
            protocol::wl_surface::WlSurface,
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
        text_input::{TextInputManagerState, TextInputSeat, TextInputUserData},
        virtual_keyboard::{
            VirtualKeyboardManagerGlobalData, VirtualKeyboardManagerState, VirtualKeyboardUserData,
        },
    },
};
use tracing::debug;

use crate::{
    focus::FocusTarget,
    security_context::can_view_privileged_desktop,
    state::{
        KylverState, resolve_committed_surface_size, vt_switch_target, window_geometry_offset,
    },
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
    if modifiers.alt && (raw == xkb::keysyms::KEY_Tab || raw == xkb::keysyms::KEY_ISO_Left_Tab) {
        return true;
    }

    false
}

/// Returns `true` when the primary seat keyboard currently has a Smithay
/// [`InputMethodKeyboardGrab`] installed.
#[must_use]
pub fn has_ime_keyboard_grab(state: &KylverState) -> bool {
    state
        .keyboard
        .with_grab(|_, grab| grab.downcast_ref::<InputMethodKeyboardGrab>().is_some())
        .unwrap_or(false)
}

/// Unsets an active [`InputMethodKeyboardGrab`] on `state.keyboard` without disturbing any other
/// grab type (such as `xdg_popup` grabs). Returns `true` if an IME grab was removed.
pub fn unset_ime_keyboard_grab(state: &mut KylverState) -> bool {
    if has_ime_keyboard_grab(state) {
        let keyboard = state.keyboard.clone();
        keyboard.unset_grab(state);
        true
    } else {
        false
    }
}

/// Synchronizes `zwp_text_input_v3` focus and IME lock-screen isolation with the current seat
/// keyboard focus target.
///
/// - When [`kylver_core::CompositorState::is_locked`] is `true`, or when focusing
///   [`FocusTarget::LockSurface`], [`FocusTarget::X11`], or `None`, clears `zwp_text_input_v3`
///   focus, removes tracked IME popups, and (when locked or focusing a lock surface) immediately
///   unsets any lingering [`InputMethodKeyboardGrab`] so lock-screen password entry can NEVER reach
///   an IME daemon.
/// - When unlocked and focusing [`FocusTarget::Wayland`] or [`FocusTarget::ShellPanel`], ensures
///   `seat.text_input()` targets that `wl_surface` without emitting duplicate `enter` events when
///   Smithay's `WlSurface` keyboard target already updated it.
pub fn sync_text_input_focus(state: &mut KylverState, focused: Option<&FocusTarget>) {
    let locked = state.core.is_locked();
    let is_lock_surface = matches!(focused, Some(FocusTarget::LockSurface(_)));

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
            if prev_focus.as_ref() != Some(&surface) {
                if prev_focus.is_some() && has_im {
                    text_input.leave();
                }
                text_input.set_focus(Some(surface));
                if has_im {
                    text_input.enter();
                }
                state.ime.last_cursor_rectangle = None;
                state.ime.pending_cursor_rectangle = None;
            }
        }
        None => {
            if prev_focus.is_some() {
                if has_im {
                    text_input.leave();
                }
                text_input.set_focus(None);
            }
            if locked || is_lock_surface {
                let _ = unset_ime_keyboard_grab(state);
            }
            state.ime.last_cursor_rectangle = None;
            state.ime.pending_cursor_rectangle = None;
            if state.ime.clear_popups() {
                state.needs_redraw = true;
            }
        }
    }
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
    let ime_grab_active = !state.core.is_locked()
        && !state.ime.is_virtual_keyboard_dispatching()
        && has_ime_keyboard_grab(state);

    if !ime_grab_active {
        let intercepted =
            keyboard.input(state, keycode, key_state, serial, time, compositor_filter);
        return ImeKeyRouting::Fallthrough(intercepted);
    }

    enum InterceptDecision<T> {
        ForwardToIme,
        Bypass(FilterResult<T>),
    }

    let (decision, mods_changed) = keyboard.input_intercept(
        state,
        keycode,
        key_state,
        |state, modifiers, keysym_handle| {
            state.modifiers = *modifiers;
            let mod_sym = keysym_handle.modified_sym();
            let raw_sym = keysym_handle.raw_syms().first().copied().unwrap_or(mod_sym);
            let overview_active = state.core.is_overview_active();
            let dnd_active = state.dnd_active;
            let session_locked = state.core.is_locked();

            let bypass = should_bypass_ime_grab(
                modifiers,
                mod_sym,
                overview_active,
                dnd_active,
                session_locked,
            ) || should_bypass_ime_grab(
                modifiers,
                raw_sym,
                overview_active,
                dnd_active,
                session_locked,
            );
            if bypass {
                InterceptDecision::Bypass(compositor_filter(state, modifiers, keysym_handle))
            } else {
                InterceptDecision::ForwardToIme
            }
        },
    );

    match decision {
        InterceptDecision::ForwardToIme => {
            keyboard.input_forward(state, keycode, key_state, serial, time, mods_changed);
            ImeKeyRouting::HandledByIme
        }
        InterceptDecision::Bypass(FilterResult::Intercept(val)) => {
            ImeKeyRouting::Fallthrough(Some(val))
        }
        InterceptDecision::Bypass(FilterResult::Forward) => {
            keyboard.input_forward(state, keycode, key_state, serial, time, mods_changed);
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
            return (Rectangle::new((x, y).into(), popup_geo.size), output_id);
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
        let x = (content_rect.x - out_x)
            .round()
            .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i32;
        let y = (content_rect.y - out_y)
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
// Wayland protocol delegation with lock-screen and re-entrancy guards
// ---------------------------------------------------------------------------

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
        if state.core.is_locked() {
            // Ensure text-input focus is cleared so Smithay still increments commit serials
            // (preventing protocol desync on unlock) while discarding all IME activation and
            // surrounding-text traffic while locked.
            let text_input = state.seat.text_input().clone();
            if text_input.focus().is_some() {
                text_input.leave();
                text_input.set_focus(None);
            }
            state.ime.pending_cursor_rectangle = None;
            state.ime.last_cursor_rectangle = None;
        } else {
            let is_focused_client = state
                .seat
                .text_input()
                .focus()
                .is_some_and(|focus| focus.id().same_client_as(&resource.id()));
            if is_focused_client {
                match &request {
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
                    zwp_text_input_v3::Request::Disable => {
                        state.ime.pending_cursor_rectangle = None;
                    }
                    zwp_text_input_v3::Request::Commit => {
                        if let Some(rect) = state.ime.pending_cursor_rectangle.take() {
                            state.ime.last_cursor_rectangle = Some(rect);
                        }
                    }
                    _ => {}
                }
            }
        }

        <TextInputManagerState as Dispatch<ZwpTextInputV3, TextInputUserData, Self>>::request(
            state, client, resource, request, data, dhandle, data_init,
        );
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        resource: &ZwpTextInputV3,
        data: &TextInputUserData,
    ) {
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
        let is_get_input_method = matches!(
            request,
            zwp_input_method_manager_v2::Request::GetInputMethod { .. }
        );
        if is_get_input_method {
            state.ime.active_input_method_count =
                state.ime.active_input_method_count.saturating_add(1);
        }
        <InputMethodManagerState as Dispatch<ZwpInputMethodManagerV2, (), Self>>::request(
            state, client, resource, request, data, dhandle, data_init,
        );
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

delegate_dispatch!(KylverState: [
    ZwpInputMethodKeyboardGrabV2: InputMethodKeyboardUserData<Self>
] => InputMethodManagerState);

delegate_dispatch!(KylverState: [
    ZwpInputPopupSurfaceV2: InputMethodPopupSurfaceUserData
] => InputMethodManagerState);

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
        let is_grab_keyboard = matches!(request, zwp_input_method_v2::Request::GrabKeyboard { .. });
        <InputMethodManagerState as Dispatch<ZwpInputMethodV2, InputMethodUserData<Self>, Self>>::request(
            state, client, resource, request, data, dhandle, data_init,
        );
        if state.core.is_locked() && is_grab_keyboard {
            debug!(
                "immediately unsetting zwp_input_method_v2 keyboard grab while session is locked"
            );
            let _ = unset_ime_keyboard_grab(state);
        }
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        resource: &ZwpInputMethodV2,
        data: &InputMethodUserData<Self>,
    ) {
        state.ime.active_input_method_count = state.ime.active_input_method_count.saturating_sub(1);
        <InputMethodManagerState as Dispatch<ZwpInputMethodV2, InputMethodUserData<Self>, Self>>::destroyed(
            state, client, resource, data,
        );
        if state.ime.clear_popups() {
            state.needs_redraw = true;
        }
    }
}

delegate_global_dispatch!(KylverState: [
    ZwpVirtualKeyboardManagerV1: VirtualKeyboardManagerGlobalData
] => VirtualKeyboardManagerState);

delegate_dispatch!(KylverState: [
    ZwpVirtualKeyboardManagerV1: ()
] => VirtualKeyboardManagerState);

impl Dispatch<ZwpVirtualKeyboardV1, VirtualKeyboardUserData<Self>> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ZwpVirtualKeyboardV1,
        request: zwp_virtual_keyboard_v1::Request,
        data: &VirtualKeyboardUserData<Self>,
        dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let is_key_or_modifiers = matches!(
            request,
            zwp_virtual_keyboard_v1::Request::Key { .. }
                | zwp_virtual_keyboard_v1::Request::Modifiers { .. }
        );
        if state.core.is_locked() && is_key_or_modifiers {
            debug!(
                "dropping zwp_virtual_keyboard_v1 key/modifiers injection while session is locked"
            );
            return;
        }

        let _dispatch_guard = state.ime.enter_virtual_keyboard_dispatch();
        <VirtualKeyboardManagerState as Dispatch<
            ZwpVirtualKeyboardV1,
            VirtualKeyboardUserData<Self>,
            Self,
        >>::request(state, client, resource, request, data, dhandle, data_init);
    }

    fn destroyed(
        state: &mut Self,
        client: ClientId,
        resource: &ZwpVirtualKeyboardV1,
        data: &VirtualKeyboardUserData<Self>,
    ) {
        <VirtualKeyboardManagerState as Dispatch<
            ZwpVirtualKeyboardV1,
            VirtualKeyboardUserData<Self>,
            Self,
        >>::destroyed(state, client, resource, data);
    }
}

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

        // 4. `Alt+Tab` and `Alt+Shift+Tab` (`ISO_Left_Tab`) ALWAYS bypass.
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
}
