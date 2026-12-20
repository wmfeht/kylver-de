// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use zbus::zvariant::Value;

use super::{LOGIND_LID_CLOSED_PROPERTY, LOGIND_MANAGER_INTERFACE};
use crate::dbus::DbusCommand;

/// Parsed outcome from an `org.freedesktop.DBus.Properties.PropertiesChanged` signal emitted on
/// `/org/freedesktop/login1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LidClosedPropertyChange {
    /// `changed_properties` contained [`LOGIND_LID_CLOSED_PROPERTY`] with a boolean value.
    Value(bool),
    /// `invalidated_properties` listed [`LOGIND_LID_CLOSED_PROPERTY`] without an inline value;
    /// callers should re-query `LidClosed` via `org.freedesktop.DBus.Properties.Get`.
    Invalidated,
    /// The signal targeted a different interface, lacked `LidClosed`, or carried a non-boolean
    /// value.
    Ignored,
}

/// Parses an `org.freedesktop.DBus.Properties.PropertiesChanged` payload from
/// `/org/freedesktop/login1` for [`LOGIND_MANAGER_INTERFACE`] / [`LOGIND_LID_CLOSED_PROPERTY`].
#[must_use]
pub fn parse_logind_lid_closed_properties_changed<'a>(
    interface_name: &str,
    changed_properties: &HashMap<&'a str, Value<'a>>,
    invalidated_properties: &[&'a str],
) -> LidClosedPropertyChange {
    if interface_name != LOGIND_MANAGER_INTERFACE {
        return LidClosedPropertyChange::Ignored;
    }
    if let Some(value) = changed_properties.get(LOGIND_LID_CLOSED_PROPERTY) {
        return match bool::try_from(value) {
            Ok(closed) => LidClosedPropertyChange::Value(closed),
            Err(_) => LidClosedPropertyChange::Ignored,
        };
    }
    if invalidated_properties.contains(&LOGIND_LID_CLOSED_PROPERTY) {
        return LidClosedPropertyChange::Invalidated;
    }
    LidClosedPropertyChange::Ignored
}

/// Events forwarded from the background `systemd-logind` system D-Bus task to the compositor main
/// loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogindEvent {
    /// Background task connected to `org.freedesktop.login1` and acquired the sleep inhibitor.
    Connected {
        /// Resolved `org.freedesktop.login1.Session` object path.
        session_path: String,
    },
    /// System D-Bus connection closed or became unavailable.
    Disconnected,
    /// `org.freedesktop.login1.Session.Lock` received (`loginctl lock-session`).
    Lock,
    /// Trusted `org.freedesktop.login1.Session.Unlock` received (`loginctl unlock-session`).
    Unlock,
    /// `org.freedesktop.login1.Manager.PrepareForSleep(before_sleep)` received.
    PrepareForSleep(bool),
    /// Authoritative `org.freedesktop.login1.Manager.LidClosed` snapshot queried on startup,
    /// system resume (`PrepareForSleep(false)`), or VT reactivation.
    LidClosedSynced(bool),
    /// Live `org.freedesktop.login1.Manager.LidClosed` transition received via
    /// `org.freedesktop.DBus.Properties.PropertiesChanged`.
    LidClosedChanged(bool),
    /// `org.freedesktop.login1.Manager.LidClosed` monitoring stopped (e.g. `PropertiesChanged`
    /// stream ended); compositor should fall back to `libinput` `Switch::Lid`.
    LidMonitoringUnavailable,
}

impl LogindEvent {
    /// Maps session/power lifecycle signals to their corresponding [`DbusCommand`] for diagnostic
    /// or event-bus interop.
    #[must_use]
    pub const fn to_dbus_command(&self) -> Option<DbusCommand> {
        match self {
            Self::Lock => Some(DbusCommand::LockSession),
            Self::Unlock => Some(DbusCommand::UnlockSession),
            Self::PrepareForSleep(true) => Some(DbusCommand::PrepareForSleep),
            Self::PrepareForSleep(false) => Some(DbusCommand::SystemResume),
            Self::Connected { .. }
            | Self::Disconnected
            | Self::LidClosedSynced(_)
            | Self::LidClosedChanged(_)
            | Self::LidMonitoringUnavailable => None,
        }
    }
}

/// Authoritative `org.freedesktop.login1.Manager.LidClosed` update surfaced by
/// [`super::LogindBridge::poll`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogindLidUpdate {
    /// Snapshot queried on startup, `PrepareForSleep(false)` resume, or VT reactivation.
    Synced(bool),
    /// Live `PropertiesChanged` transition on `org.freedesktop.login1.Manager.LidClosed`.
    Changed(bool),
    /// `systemd-logind` disconnected or lid property monitoring stopped; fall back to `libinput`.
    Unavailable,
}

pub(super) const fn merge_lid_update(
    prev: Option<LogindLidUpdate>,
    next: LogindLidUpdate,
) -> Option<LogindLidUpdate> {
    match (prev, next) {
        (Some(LogindLidUpdate::Changed(prev_closed)), LogindLidUpdate::Synced(next_closed))
            if prev_closed == next_closed =>
        {
            Some(LogindLidUpdate::Changed(prev_closed))
        }
        (_, other) => Some(other),
    }
}
