// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use zbus::{
    Connection,
    message::Header,
    zvariant::{OwnedFd, OwnedObjectPath, OwnedValue},
};

use super::{
    AVAILABLE_DEVICE_TYPES, REMOTE_DESKTOP_VERSION, RemoteDesktopBackend,
    translate::NormalizedInputEvent,
};
use crate::{
    portal_wayland::{VirtualPointerAxis, VirtualPointerAxisSource},
    request::PortalCallContext,
};

// Holds no strong Connection clone to avoid Arc cycles with SessionRegistry/DbusConnection.
pub(super) struct RemoteDesktopDbusInterface {
    pub(super) backend: RemoteDesktopBackend,
}

#[zbus::interface(name = "org.freedesktop.impl.portal.RemoteDesktop")]
impl RemoteDesktopDbusInterface {
    #[zbus(name = "CreateSession")]
    pub(super) async fn create_session(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        app_id: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let sender = header.sender().map(|s| s.to_string());
        self.backend
            .create_session(Some(conn), sender, handle, session_handle, app_id, options)
            .await
    }

    #[zbus(name = "SelectDevices")]
    pub(super) fn select_devices(
        &self,
        #[zbus(header)] header: Header<'_>,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        app_id: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let sender = header.sender().map(|s| s.to_string());
        self.backend.select_devices(
            sender.as_deref(),
            &handle,
            &session_handle,
            &app_id,
            &options,
        )
    }

    #[zbus(name = "Start")]
    #[expect(
        clippy::too_many_arguments,
        reason = "D-Bus method signature mirrors XDG RemoteDesktop.Start plus zbus header/connection"
    )]
    pub(super) async fn start(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        app_id: String,
        parent_window: String,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let sender = header.sender().map(|s| s.to_string());
        let ctx = PortalCallContext {
            connection: Some(conn),
            caller_bus_name: sender.as_deref(),
        };
        self.backend
            .start(ctx, handle, session_handle, app_id, parent_window, options)
            .await
    }

    #[zbus(name = "NotifyPointerMotion")]
    pub(super) fn notify_pointer_motion(
        &self,
        #[zbus(header)] header: Header<'_>,
        session_handle: OwnedObjectPath,
        _options: HashMap<String, OwnedValue>,
        dx: f64,
        dy: f64,
    ) {
        let sender = header.sender().map(|s| s.as_str());
        self.backend.dispatch_notify(
            sender,
            session_handle.as_str(),
            NormalizedInputEvent::PointerMotion {
                time_ms: super::now_ms(),
                dx,
                dy,
            },
            true,
        );
    }

    #[zbus(name = "NotifyPointerMotionAbsolute")]
    pub(super) fn notify_pointer_motion_absolute(
        &self,
        #[zbus(header)] header: Header<'_>,
        session_handle: OwnedObjectPath,
        _options: HashMap<String, OwnedValue>,
        stream: u32,
        x: f64,
        y: f64,
    ) {
        let sender = header.sender().map(|s| s.as_str());
        self.backend.dispatch_notify(
            sender,
            session_handle.as_str(),
            NormalizedInputEvent::PointerMotionAbsolute {
                time_ms: super::now_ms(),
                stream_id: stream,
                x,
                y,
            },
            true,
        );
    }

    #[zbus(name = "NotifyPointerButton")]
    pub(super) fn notify_pointer_button(
        &self,
        #[zbus(header)] header: Header<'_>,
        session_handle: OwnedObjectPath,
        _options: HashMap<String, OwnedValue>,
        button: i32,
        state: u32,
    ) {
        let Ok(evdev_btn) = u32::try_from(button) else {
            return;
        };
        if state > 1 {
            return;
        }
        let sender = header.sender().map(|s| s.as_str());
        self.backend.dispatch_notify(
            sender,
            session_handle.as_str(),
            NormalizedInputEvent::PointerButton {
                time_ms: super::now_ms(),
                button: evdev_btn,
                pressed: state == 1,
            },
            true,
        );
    }

    #[zbus(name = "NotifyPointerAxis")]
    pub(super) fn notify_pointer_axis(
        &self,
        #[zbus(header)] header: Header<'_>,
        session_handle: OwnedObjectPath,
        options: HashMap<String, OwnedValue>,
        dx: f64,
        dy: f64,
    ) {
        let finish = options
            .get("finish")
            .and_then(|v| bool::try_from(v).ok())
            .unwrap_or(false);
        let sender = header.sender().map(|s| s.as_str());
        self.backend.dispatch_notify(
            sender,
            session_handle.as_str(),
            NormalizedInputEvent::PointerAxis {
                time_ms: super::now_ms(),
                dx,
                dy,
                source: VirtualPointerAxisSource::Continuous,
                finish,
            },
            true,
        );
    }

    #[zbus(name = "NotifyPointerAxisDiscrete")]
    pub(super) fn notify_pointer_axis_discrete(
        &self,
        #[zbus(header)] header: Header<'_>,
        session_handle: OwnedObjectPath,
        _options: HashMap<String, OwnedValue>,
        axis: u32,
        steps: i32,
    ) {
        let parsed_axis = match axis {
            0 => VirtualPointerAxis::Vertical,
            1 => VirtualPointerAxis::Horizontal,
            _ => return,
        };
        let sender = header.sender().map(|s| s.as_str());
        self.backend.dispatch_notify(
            sender,
            session_handle.as_str(),
            NormalizedInputEvent::PointerAxisDiscrete {
                time_ms: super::now_ms(),
                axis: parsed_axis,
                steps: steps.clamp(-64, 64),
            },
            true,
        );
    }

    #[zbus(name = "NotifyKeyboardKeycode")]
    pub(super) fn notify_keyboard_keycode(
        &self,
        #[zbus(header)] header: Header<'_>,
        session_handle: OwnedObjectPath,
        _options: HashMap<String, OwnedValue>,
        keycode: i32,
        state: u32,
    ) {
        let Ok(evdev_keycode) = u32::try_from(keycode) else {
            return;
        };
        if state > 1 {
            return;
        }
        let sender = header.sender().map(|s| s.as_str());
        self.backend.dispatch_notify(
            sender,
            session_handle.as_str(),
            NormalizedInputEvent::KeyboardKeycode {
                time_ms: super::now_ms(),
                evdev_keycode,
                pressed: state == 1,
            },
            false,
        );
    }

    #[zbus(name = "NotifyKeyboardKeysym")]
    pub(super) fn notify_keyboard_keysym(
        &self,
        #[zbus(header)] header: Header<'_>,
        session_handle: OwnedObjectPath,
        _options: HashMap<String, OwnedValue>,
        keysym: i32,
        state: u32,
    ) {
        let Ok(raw_sym) = u32::try_from(keysym) else {
            return;
        };
        if state > 1 {
            return;
        }
        let sender = header.sender().map(|s| s.as_str());
        self.backend.dispatch_notify(
            sender,
            session_handle.as_str(),
            NormalizedInputEvent::KeyboardKeysym {
                time_ms: super::now_ms(),
                keysym: raw_sym,
                pressed: state == 1,
            },
            false,
        );
    }

    #[zbus(name = "NotifyTouchDown")]
    #[expect(
        clippy::too_many_arguments,
        reason = "D-Bus method signature mirrors XDG RemoteDesktop.NotifyTouchDown plus zbus header"
    )]
    pub(super) fn notify_touch_down(
        &self,
        #[zbus(header)] header: Header<'_>,
        session_handle: OwnedObjectPath,
        _options: HashMap<String, OwnedValue>,
        stream: u32,
        slot: u32,
        x: f64,
        y: f64,
    ) {
        let sender = header.sender().map(|s| s.as_str());
        self.backend.dispatch_notify(
            sender,
            session_handle.as_str(),
            NormalizedInputEvent::TouchDown {
                time_ms: super::now_ms(),
                stream_id: stream,
                slot,
                x,
                y,
            },
            true,
        );
    }

    #[zbus(name = "NotifyTouchMotion")]
    #[expect(
        clippy::too_many_arguments,
        reason = "D-Bus method signature mirrors XDG RemoteDesktop.NotifyTouchMotion plus zbus header"
    )]
    pub(super) fn notify_touch_motion(
        &self,
        #[zbus(header)] header: Header<'_>,
        session_handle: OwnedObjectPath,
        _options: HashMap<String, OwnedValue>,
        stream: u32,
        slot: u32,
        x: f64,
        y: f64,
    ) {
        let sender = header.sender().map(|s| s.as_str());
        self.backend.dispatch_notify(
            sender,
            session_handle.as_str(),
            NormalizedInputEvent::TouchMotion {
                time_ms: super::now_ms(),
                stream_id: stream,
                slot,
                x,
                y,
            },
            true,
        );
    }

    #[zbus(name = "NotifyTouchUp")]
    pub(super) fn notify_touch_up(
        &self,
        #[zbus(header)] header: Header<'_>,
        session_handle: OwnedObjectPath,
        _options: HashMap<String, OwnedValue>,
        slot: u32,
    ) {
        let sender = header.sender().map(|s| s.as_str());
        self.backend.dispatch_notify(
            sender,
            session_handle.as_str(),
            NormalizedInputEvent::TouchUp {
                time_ms: super::now_ms(),
                slot,
            },
            true,
        );
    }

    #[zbus(name = "ConnectToEIS")]
    pub(super) fn connect_to_eis(
        &self,
        #[zbus(header)] header: Header<'_>,
        session_handle: OwnedObjectPath,
        app_id: String,
        _options: HashMap<String, OwnedValue>,
    ) -> zbus::fdo::Result<OwnedFd> {
        let sender = header.sender().map(|s| s.as_str());
        self.backend
            .connect_to_eis(sender, session_handle.as_str(), &app_id)
            .map(OwnedFd::from)
    }

    #[zbus(property, name = "AvailableDeviceTypes")]
    pub(super) fn available_device_types(&self) -> u32 {
        AVAILABLE_DEVICE_TYPES
    }

    #[zbus(property, name = "version")]
    pub(super) fn version(&self) -> u32 {
        REMOTE_DESKTOP_VERSION
    }
}
