// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use zbus::zvariant::Value;

use super::{LOGIND_LID_CLOSED_PROPERTY, LOGIND_MANAGER_INTERFACE};
use crate::dbus::DbusCommand;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LidClosedPropertyChange {
    Value(bool),
    Invalidated,
    Ignored,
}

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogindEvent {
    Connected { session_path: String },
    Disconnected,
    Lock,
    Unlock,
    PrepareForSleep(bool),
    LidClosedSynced(bool),
    LidClosedChanged(bool),
    LidMonitoringUnavailable,
}

impl LogindEvent {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogindLidUpdate {
    Synced(bool),
    Changed(bool),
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
