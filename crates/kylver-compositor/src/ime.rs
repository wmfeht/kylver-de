// SPDX-License-Identifier: MIT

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

pub const IME_POPUP_CARET_GAP_PX: i32 = 4;

pub const MAX_IME_POPUPS: usize = 16;

pub const MAX_SURFACE_PARENT_DEPTH: usize = 32;

#[derive(Debug)]
pub struct ImeManagerStates {
    pub text_input_manager: TextInputManagerState,
    pub input_method_manager: InputMethodManagerState,
    pub virtual_keyboard_manager: VirtualKeyboardManagerState,
}

impl ImeManagerStates {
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

#[derive(Debug, Default)]
pub struct ImeState {
    managers: Option<ImeManagerStates>,
    popups: Vec<ImePopupEntry>,
    last_cursor_rectangle: Option<Rectangle<i32, Logical>>,
    pending_cursor_rectangle: Option<Rectangle<i32, Logical>>,
    virtual_keyboard_dispatch_depth: Arc<AtomicU32>,
    active_input_method_count: usize,
    active_input_method_client: Option<ClientId>,
    grabbed_physical_keys: Vec<ImeGrabbedKey>,
    pub(crate) client_keys: routing::ClientKeys,
    last_focused_surface: Option<ObjectId>,
    text_input_instances: HashMap<ObjectId, TextInputInstanceState>,
    active_text_input_id: Option<ObjectId>,
    pending_im_preedit: Option<ActivePreedit>,
    active_im_preedit: Option<ActivePreedit>,
    im_has_pending_events: bool,
}

impl ImeState {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn new_with_globals(display: &DisplayHandle) -> Self {
        Self {
            managers: Some(ImeManagerStates::register(display)),
            ..Self::default()
        }
    }

    #[must_use]
    pub const fn managers(&self) -> Option<&ImeManagerStates> {
        self.managers.as_ref()
    }

    #[must_use]
    pub const fn has_input_method(&self) -> bool {
        self.active_input_method_count > 0
    }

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

pub fn clear_ime_for_session_lock(state: &mut KylverState) {
    let _ = unset_ime_keyboard_grab(state);
    sync_text_input_focus(state, None);
}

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImeKeyRouting<T> {
    HandledByIme,
    Fallthrough(Option<T>),
}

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
        routing::finish_keyboard_grab(state);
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
mod probe;

#[cfg(test)]
mod tests;
