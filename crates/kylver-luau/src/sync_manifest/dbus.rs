// SPDX-License-Identifier: MIT

use super::SyncDbusRule;

/// Dangerous session D-Bus destinations unconditionally forbidden in `permissions.dbus` and
/// `ReloadAction::Dbus`.
const FORBIDDEN_DBUS_DESTINATIONS: &[&str] = &[
    "org.freedesktop.systemd1",
    "org.freedesktop.secrets",
    "org.freedesktop.Flatpak",
    "org.gnome.Shell",
    "org.kde.KWin",
    "org.freedesktop.DBus",
    "org.kylver.Compositor",
];

/// Returns `true` if `destination` is a denylisted session/system D-Bus bus name or unique `:`
/// bus connection name.
#[must_use]
pub fn is_forbidden_dbus_destination(destination: &str) -> bool {
    let trimmed = destination.trim();
    if trimmed.is_empty() || trimmed.starts_with(':') {
        return true;
    }
    FORBIDDEN_DBUS_DESTINATIONS.iter().any(|forbidden| {
        trimmed.eq_ignore_ascii_case(forbidden)
            || (trimmed.len() > forbidden.len()
                && trimmed[..forbidden.len()].eq_ignore_ascii_case(forbidden)
                && trimmed.as_bytes()[forbidden.len()] == b'.')
    })
}

#[derive(PartialEq, Eq)]
pub(crate) struct DbusCall<'a> {
    pub(crate) destination: &'a str,
    pub(crate) path: &'a str,
    pub(crate) interface: &'a str,
    pub(crate) method: &'a str,
}

impl<'a> From<&'a SyncDbusRule> for DbusCall<'a> {
    fn from(rule: &'a SyncDbusRule) -> Self {
        Self {
            destination: &rule.destination,
            path: &rule.path,
            interface: &rule.interface,
            method: &rule.method,
        }
    }
}

impl DbusCall<'_> {
    pub(crate) fn validate(&self) -> Result<(), String> {
        let destination = self.destination;
        if is_forbidden_dbus_destination(destination) {
            return Err(format!("D-Bus destination `{destination}` is forbidden"));
        }
        DbusName::Destination.validate(destination)?;
        validate_dbus_object_path(self.path)?;
        DbusName::Interface.validate(self.interface)?;
        validate_dbus_member_name(self.method)
    }
}

enum DbusName {
    Destination,
    Interface,
}

impl DbusName {
    fn label(&self) -> &'static str {
        match self {
            Self::Destination => "destination",
            Self::Interface => "interface",
        }
    }

    fn validate(&self, name: &str) -> Result<(), String> {
        let label = self.label();
        if !(1..=255).contains(&name.len()) || self.is_unique_name(name) {
            return Err(format!("invalid D-Bus {label} `{name}`"));
        }
        if !name.contains('.') {
            return Err(format!(
                "D-Bus {label} `{name}` must contain at least two `.`-separated elements"
            ));
        }
        for elem in name.split('.') {
            let Some(first) = elem.bytes().next() else {
                return Err(format!("D-Bus {label} `{name}` contains an empty element"));
            };
            if first.is_ascii_digit() || !elem.bytes().all(|b| self.allows(b)) {
                return Err(format!(
                    "D-Bus {label} `{name}` contains invalid element `{elem}`"
                ));
            }
        }
        Ok(())
    }

    fn is_unique_name(&self, name: &str) -> bool {
        matches!(self, Self::Destination) && name.starts_with(':')
    }

    fn allows(&self, b: u8) -> bool {
        is_dbus_char(b) || (matches!(self, Self::Destination) && b == b'-')
    }
}

fn is_dbus_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn validate_dbus_object_path(path: &str) -> Result<(), String> {
    if !path.starts_with('/') || path.contains('\0') {
        return Err(format!("invalid D-Bus object path `{path}`"));
    }
    if path == "/" {
        return Ok(());
    }
    if path.ends_with('/') {
        return Err(format!("D-Bus object path `{path}` must not end with `/`"));
    }
    for seg in path[1..].split('/') {
        if seg.is_empty() || !seg.bytes().all(is_dbus_char) {
            return Err(format!(
                "D-Bus object path `{path}` contains invalid segment `{seg}`"
            ));
        }
    }
    Ok(())
}

fn validate_dbus_member_name(method: &str) -> Result<(), String> {
    let Some(first) = method.bytes().next() else {
        return Err("D-Bus method name must not be empty".to_owned());
    };
    if method.len() > 255 || !valid_member(first, method.bytes()) {
        return Err(format!("invalid D-Bus method name `{method}`"));
    }
    Ok(())
}

fn valid_member(first: u8, mut bytes: std::str::Bytes<'_>) -> bool {
    !first.is_ascii_digit() && bytes.all(is_dbus_char)
}
