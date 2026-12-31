// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use zbus::{
    Connection,
    message::Header,
    object_server::SignalEmitter,
    zvariant::{OwnedFd, OwnedObjectPath, OwnedValue},
};

use super::{INPUT_CAPTURE_VERSION, InputCaptureBackend, SUPPORTED_CAPABILITIES};
use crate::request::PortalCallContext;

// Holds no strong Connection clone to avoid Arc cycles with SessionRegistry/DbusConnection.
pub(super) struct InputCaptureDbusInterface {
    pub(super) backend: InputCaptureBackend,
}

#[zbus::interface(name = "org.freedesktop.impl.portal.InputCapture")]
impl InputCaptureDbusInterface {
    #[zbus(name = "CreateSession")]
    #[expect(
        clippy::too_many_arguments,
        reason = "D-Bus method signature mirrors XDG InputCapture.CreateSession plus zbus header/connection"
    )]
    pub(super) async fn create_session(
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
            .create_session(ctx, handle, session_handle, app_id, parent_window, options)
            .await
    }

    #[zbus(name = "GetZones")]
    pub(super) async fn get_zones(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        options: HashMap<String, OwnedValue>,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let sender = header.sender().map(|s| s.to_string());
        let ctx = PortalCallContext {
            connection: Some(conn),
            caller_bus_name: sender.as_deref(),
        };
        self.backend
            .get_zones(ctx, handle, session_handle, options)
            .await
    }

    #[zbus(name = "SetPointerBarriers")]
    #[expect(
        clippy::too_many_arguments,
        reason = "D-Bus method signature mirrors XDG InputCapture.SetPointerBarriers plus zbus header/connection"
    )]
    pub(super) async fn set_pointer_barriers(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] header: Header<'_>,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        options: HashMap<String, OwnedValue>,
        barriers: Vec<HashMap<String, OwnedValue>>,
        zone_set: u32,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let sender = header.sender().map(|s| s.to_string());
        let ctx = PortalCallContext {
            connection: Some(conn),
            caller_bus_name: sender.as_deref(),
        };
        self.backend
            .set_pointer_barriers(ctx, handle, session_handle, options, barriers, zone_set)
            .await
    }

    #[zbus(name = "Enable")]
    pub(super) fn enable(
        &self,
        #[zbus(header)] header: Header<'_>,
        session_handle: OwnedObjectPath,
        _options: HashMap<String, OwnedValue>,
    ) -> zbus::fdo::Result<()> {
        let sender = header.sender().map(|s| s.as_str());
        self.backend.enable(sender, session_handle.as_str())
    }

    #[zbus(name = "Disable")]
    pub(super) fn disable(
        &self,
        #[zbus(header)] header: Header<'_>,
        session_handle: OwnedObjectPath,
        _options: HashMap<String, OwnedValue>,
    ) -> zbus::fdo::Result<()> {
        let sender = header.sender().map(|s| s.as_str());
        self.backend.disable(sender, session_handle.as_str())
    }

    #[zbus(name = "Release")]
    pub(super) fn release(
        &self,
        #[zbus(header)] header: Header<'_>,
        session_handle: OwnedObjectPath,
        options: HashMap<String, OwnedValue>,
    ) -> zbus::fdo::Result<()> {
        let sender = header.sender().map(|s| s.as_str());
        self.backend
            .release(sender, session_handle.as_str(), &options)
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

    #[zbus(signal, name = "Disabled")]
    pub(super) async fn disabled(
        emitter: &SignalEmitter<'_>,
        session_handle: OwnedObjectPath,
        options: HashMap<String, OwnedValue>,
    ) -> zbus::Result<()>;

    #[zbus(signal, name = "Activated")]
    pub(super) async fn activated(
        emitter: &SignalEmitter<'_>,
        session_handle: OwnedObjectPath,
        options: HashMap<String, OwnedValue>,
    ) -> zbus::Result<()>;

    #[zbus(signal, name = "Deactivated")]
    pub(super) async fn deactivated(
        emitter: &SignalEmitter<'_>,
        session_handle: OwnedObjectPath,
        options: HashMap<String, OwnedValue>,
    ) -> zbus::Result<()>;

    #[zbus(signal, name = "ZonesChanged")]
    pub(super) async fn zones_changed(
        emitter: &SignalEmitter<'_>,
        session_handle: OwnedObjectPath,
        options: HashMap<String, OwnedValue>,
    ) -> zbus::Result<()>;

    #[zbus(property, name = "SupportedCapabilities")]
    pub(super) fn supported_capabilities(&self) -> u32 {
        SUPPORTED_CAPABILITIES
    }

    #[zbus(property, name = "version")]
    pub(super) fn version(&self) -> u32 {
        INPUT_CAPTURE_VERSION
    }
}
