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
//!   [`smithay::wayland::input_method::InputMethodKeyboardGrab`], `zwp_text_input_v3` focus is cleared and never attached to
//!   [`crate::focus::FocusTarget::LockSurface`], IME popups are suppressed/cleared, and `zwp_virtual_keyboard_v1`
//!   key and modifier injections are dropped at protocol dispatch time.

use std::{
    collections::HashMap,
    sync::{Arc, atomic::AtomicU32},
};

use crate::{
    security_context::can_view_privileged_desktop, state::KylverState,
    virtual_keyboard::VirtualKeyboardManagerState,
};

use smithay::{
    backend::input::{KeyState, Keycode},
    input::keyboard::{FilterResult, Keysym, KeysymHandle, ModifiersState},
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
        },
    },
    utils::{Logical, Rectangle, Serial},
    wayland::{
        input_method::{
            InputMethodKeyboardUserData, InputMethodManagerGlobalData, InputMethodManagerState,
            InputMethodPopupSurfaceUserData, InputMethodUserData,
        },
        text_input::{TextInputManagerState, TextInputUserData},
    },
};
use tracing::debug;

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
    /// back into [`smithay::wayland::input_method::InputMethodKeyboardGrab`].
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
}

mod popup;
mod routing;
mod text_input;

pub use popup::{
    ImePopupEntry, compute_ime_popup_position, on_ime_popup_commit, resolve_parent_geometry,
};
pub(crate) use routing::ImeGrabbedKey;
pub use routing::{
    VirtualKeyboardDispatchGuard, has_ime_keyboard_grab, is_ime_keyboard_grab,
    unset_ime_keyboard_grab,
};
pub use text_input::sync_text_input_focus;
use text_input::{ActivePreedit, TextInputInstanceState};

fn clear_ime_popups(state: &mut KylverState) {
    if state.ime.clear_popups() {
        state.needs_redraw = true;
    }
}

/// Tears down any active [`smithay::wayland::input_method::InputMethodKeyboardGrab`], clears `zwp_text_input_v3` focus, and
/// removes all tracked IME popups upon session lock.
///
/// Must NOT be called re-entrantly from inside [`smithay::input::SeatHandler::focus_changed`]
/// because unsetting the keyboard grab acquires Smithay's `KeyboardHandle` internal mutex.
pub fn clear_ime_for_session_lock(state: &mut KylverState) {
    let _ = unset_ime_keyboard_grab(state);
    sync_text_input_focus(state, None);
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

    routing::is_reserved_key(modifiers, keysym, dnd_active)
}

/// Outcome of routing a hardware keyboard event through [`route_hardware_key_with_ime`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImeKeyRouting<T> {
    /// The key event was forwarded directly to the active [`smithay::wayland::input_method::InputMethodKeyboardGrab`] (bypassing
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
///   [`smithay::wayland::input_method::InputMethodKeyboardGrab`] is immediately unset and the event always falls through to
///   `compositor_filter` / `FocusTarget::LockSurface`.
/// - During [`ImeState::is_virtual_keyboard_dispatching`], forwarded keys go directly
///   to the focused client if an IME grab is installed, avoiding a feedback loop.
/// - When an IME grab is active and unlocked, evaluates [`should_bypass_ime_grab`] against both the
///   modified and raw keysyms; non-bypassed keys forward directly to [`smithay::wayland::input_method::InputMethodKeyboardGrab`]
///   ([`ImeKeyRouting::HandledByIme`]), while bypassed keys execute `compositor_filter`.
/// - If a bypassed event during overview or active drag-and-drop returns [`FilterResult::Forward`],
///   it is NOT leaked into [`smithay::wayland::input_method::InputMethodKeyboardGrab`]; if the session became locked during
///   `compositor_filter`, any active [`smithay::wayland::input_method::InputMethodKeyboardGrab`] is unset before forwarding.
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

    routing::KeyEvent {
        keyboard,
        keycode,
        key_state,
        serial,
        time,
    }
    .route(state, has_ime_grab, compositor_filter)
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
        if !text_input::valid_wire_enums(&request) {
            return;
        }
        let commit = text_input::prepare_request(state, resource, &request);
        <TextInputManagerState as Dispatch<ZwpTextInputV3, TextInputUserData, Self>>::request(
            state, client, resource, request, data, dhandle, data_init,
        );

        if let Some(commit) = commit {
            commit.finish(state, resource);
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
                let _ = data_init.init(keyboard, InertImeChild);
            }
            zwp_input_method_v2::Request::GetInputPopupSurface { id, .. } => {
                let _ = data_init.init(id, InertImeChild);
            }
            _ => {}
        }
    }
}

/// Unlike the inert input method itself, these children cannot create further objects.
struct InertImeChild;

impl<R: Resource> Dispatch<R, InertImeChild> for KylverState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &R,
        _: R::Request,
        _: &InertImeChild,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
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
        if state.core.is_locked() && !matches!(request, zwp_input_method_v2::Request::Destroy) {
            reject_locked_request(request, data_init);
            return;
        }
        state.ime.track_input_method_request(&request);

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
        clear_ime_popups(state);
    }
}

fn reject_locked_request(
    request: zwp_input_method_v2::Request,
    data_init: &mut DataInit<'_, KylverState>,
) {
    match request {
        zwp_input_method_v2::Request::CommitString { .. }
        | zwp_input_method_v2::Request::SetPreeditString { .. }
        | zwp_input_method_v2::Request::DeleteSurroundingText { .. }
        | zwp_input_method_v2::Request::Commit { .. } => {
            debug!("ignoring zwp_input_method_v2 text request while session is locked");
        }
        zwp_input_method_v2::Request::GrabKeyboard { keyboard } => {
            debug!(
                "rejecting zwp_input_method_v2 grab_keyboard with inert resource while session is locked"
            );
            let _ = data_init.init(keyboard, InertImeChild);
        }
        zwp_input_method_v2::Request::GetInputPopupSurface { id, .. } => {
            debug!(
                "rejecting zwp_input_method_v2 get_input_popup_surface with inert resource while session is locked"
            );
            let _ = data_init.init(id, InertImeChild);
        }
        _ => {
            debug!("ignoring unknown zwp_input_method_v2 request while session is locked");
        }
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
        InputMethodManagerState::request(
            state, client, resource, request, data, dhandle, data_init,
        );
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

// `zwp_virtual_keyboard_manager_v1` and `zwp_virtual_keyboard_v1` dispatch are implemented in
// `crate::virtual_keyboard` so virtual-keyboard input routes through `KylverState::handle_key_event`
// and releases held keys & modifiers cleanly on destroy.

#[cfg(test)]
mod probe {
    //! Wayland probes for global visibility, text-input focus and shell commands.
    use super::KylverState;
    use kylver_protocol::wayland::client::{
        kylver_shell_manager_v1::KylverShellManagerV1 as ClientShellManager,
        kylver_shell_panel_v1::KylverShellPanelV1 as ClientShellPanel,
    };
    use smithay::reexports::wayland_server::Display;
    use std::{collections::BTreeSet, os::unix::net::UnixStream};
    use wayland_client::{
        Connection, Dispatch, EventQueue, QueueHandle,
        protocol::{
            wl_compositor::WlCompositor,
            wl_registry::{self, WlRegistry},
            wl_seat::WlSeat,
            wl_subcompositor::WlSubcompositor,
            wl_subsurface::WlSubsurface,
            wl_surface::WlSurface,
        },
    };
    use wayland_protocols::wp::text_input::zv3::client::{
        zwp_text_input_manager_v3::ZwpTextInputManagerV3,
        zwp_text_input_v3::{self, ZwpTextInputV3},
    };
    use wayland_protocols::xdg::shell::client::{
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::XdgToplevel,
        xdg_wm_base::{self, XdgWmBase},
    };

    use kylver_protocol::wayland::client::kylver_shell_manager_v1::Event as ShellManagerEvent;
    #[derive(Default)]
    pub(super) struct GlobalsProbeClient {
        pub(super) globals: BTreeSet<String>,
        pub(super) compositor: Option<WlCompositor>,
        pub(super) subcompositor: Option<WlSubcompositor>,
        pub(super) wm_base: Option<XdgWmBase>,
        seat: Option<WlSeat>,
        text_input_mgr: Option<ZwpTextInputManagerV3>,
        pub(super) shell_mgr: Option<ClientShellManager>,
        pub(super) text_input_entered: Vec<WlSurface>,
        pub(super) text_input_left: usize,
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

    wayland_client::delegate_noop!(GlobalsProbeClient: ignore WlCompositor);
    wayland_client::delegate_noop!(GlobalsProbeClient: ignore WlSubcompositor);
    wayland_client::delegate_noop!(GlobalsProbeClient: ignore WlSubsurface);
    wayland_client::delegate_noop!(GlobalsProbeClient: ignore ClientShellManager);
    wayland_client::delegate_noop!(GlobalsProbeClient: ignore ClientShellPanel);
    wayland_client::delegate_noop!(GlobalsProbeClient: ignore WlSurface);
    wayland_client::delegate_noop!(GlobalsProbeClient: ignore WlSeat);
    wayland_client::delegate_noop!(GlobalsProbeClient: ignore XdgToplevel);
    wayland_client::delegate_noop!(GlobalsProbeClient: ignore ZwpTextInputManagerV3);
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
            let xdg_surface::Event::Configure { serial } = event else {
                return;
            };
            xdg_surface.ack_configure(serial);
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

    pub(super) struct Probe {
        conn: Connection,
        pub(super) queue: EventQueue<GlobalsProbeClient>,
        pub(super) client: GlobalsProbeClient,
        _registry: WlRegistry,
    }

    impl Probe {
        pub(super) fn create_toplevel(&self) -> XdgToplevel {
            let qh = self.queue.handle();
            let surface = self
                .client
                .compositor
                .as_ref()
                .expect("comp")
                .create_surface(&qh, ());
            let xdg = self
                .client
                .wm_base
                .as_ref()
                .expect("wm_base")
                .get_xdg_surface(&surface, &qh, ());
            let top = xdg.get_toplevel(&qh, ());
            surface.commit();
            top
        }

        pub(super) fn map_text_input(
            &mut self,
            display: &mut Display<KylverState>,
            state: &mut KylverState,
        ) -> (ZwpTextInputV3, XdgToplevel) {
            let qh = self.queue.handle();
            let compositor = self.client.compositor.clone().expect("wl_compositor");
            let wm_base = self.client.wm_base.clone().expect("xdg_wm_base");
            let ti = self.bind_text_input(&qh);

            let surface = compositor.create_surface(&qh, ());
            let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
            let toplevel = xdg_surface.get_toplevel(&qh, ());
            surface.commit();
            self.pump(display, state);
            (ti, toplevel)
        }

        fn bind_text_input(&self, qh: &QueueHandle<GlobalsProbeClient>) -> ZwpTextInputV3 {
            let seat = self.client.seat.as_ref().expect("wl_seat");
            self.client
                .text_input_mgr
                .as_ref()
                .expect("zwp_text_input_manager_v3")
                .get_text_input(seat, qh, ())
        }

        pub(super) fn connect(
            socket: UnixStream,
            display: &mut Display<KylverState>,
            state: &mut KylverState,
        ) -> Self {
            let conn = Connection::from_socket(socket).expect("connect probe");
            let queue = conn.new_event_queue::<GlobalsProbeClient>();
            let registry = conn.display().get_registry(&queue.handle(), ());
            let mut probe = Self {
                conn,
                queue,
                client: GlobalsProbeClient::default(),
                _registry: registry,
            };
            probe.pump(display, state);
            probe
        }

        pub(super) fn pump(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
            let Self {
                conn,
                queue,
                client,
                ..
            } = self;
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
    }

    #[derive(Default)]
    pub(super) struct ShellCmdProbe {
        pub(super) manager: Option<ClientShellManager>,
        pub(super) commands: Vec<(u32, String, String, String)>,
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
                state.manager =
                    Some(registry.bind::<ClientShellManager, _, _>(name, version.min(5), qh, ()));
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

    pub(super) struct ShellProbe {
        conn: Connection,
        queue: EventQueue<ShellCmdProbe>,
        pub(super) client: ShellCmdProbe,
        _registry: WlRegistry,
    }

    impl ShellProbe {
        pub(super) fn connect(socket: UnixStream) -> Self {
            let conn = Connection::from_socket(socket).expect("connect shell");
            let queue = conn.new_event_queue::<ShellCmdProbe>();
            let client = ShellCmdProbe::default();
            let registry = conn.display().get_registry(&queue.handle(), ());
            Self {
                conn,
                queue,
                client,
                _registry: registry,
            }
        }

        pub(super) fn pump(&mut self, display: &mut Display<KylverState>, state: &mut KylverState) {
            for _ in 0..4 {
                let _ = self.conn.flush();
                display.dispatch_clients(state).expect("dispatch");
                display.flush_clients().expect("flush");
                if let Some(guard) = self.queue.prepare_read() {
                    let _ = guard.read();
                }
                self.queue
                    .dispatch_pending(&mut self.client)
                    .expect("dispatch shell probe");
            }
        }
    }
}

#[cfg(test)]
mod tests;
