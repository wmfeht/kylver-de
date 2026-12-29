// SPDX-License-Identifier: MIT

use std::future::Future;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use kylver_protocol::ipc::{DiagnosticCheck, DiagnosticRequirement, DiagnosticStatus};
use zbus::Connection;
use zbus::fdo::{DBusProxy, PropertiesProxy};
use zbus::names::{BusName, InterfaceName};

use super::elapsed_ms;

#[derive(Clone, Debug)]
pub struct ProbeSpec {
    pub id: &'static str,
    pub category: &'static str,
    pub name: &'static str,
    pub requirement: DiagnosticRequirement,
    pub timeout_hint: &'static str,
}

#[derive(Clone, Debug)]
pub struct ProbeOutcome {
    pub status: DiagnosticStatus,
    pub version: Option<String>,
    pub summary: String,
    pub detail: Option<String>,
    pub remediation: Option<String>,
}

impl ProbeOutcome {
    #[must_use]
    pub fn ok(summary: impl Into<String>) -> Self {
        Self {
            status: DiagnosticStatus::Ok,
            version: None,
            summary: summary.into(),
            detail: None,
            remediation: None,
        }
    }

    #[must_use]
    pub fn with_status(status: DiagnosticStatus, summary: impl Into<String>) -> Self {
        Self {
            status,
            version: None,
            summary: summary.into(),
            detail: None,
            remediation: None,
        }
    }

    #[must_use]
    pub fn version(mut self, version: Option<String>) -> Self {
        self.version = version;
        self
    }

    #[must_use]
    pub fn detail(mut self, detail: Option<String>) -> Self {
        self.detail = detail;
        self
    }

    #[must_use]
    pub fn remediation(mut self, remediation: impl Into<String>) -> Self {
        self.remediation = Some(remediation.into());
        self
    }
}

pub async fn execute_with_timeout(
    spec: ProbeSpec,
    timeout: Duration,
    fut: impl Future<Output = ProbeOutcome>,
) -> DiagnosticCheck {
    let started = Instant::now();
    let outcome = match tokio::time::timeout(timeout, fut).await {
        Ok(outcome) => outcome,
        Err(_) => ProbeOutcome::with_status(
            DiagnosticStatus::TimedOut,
            format!(
                "{} did not respond within {} ms",
                spec.name,
                timeout.as_millis()
            ),
        )
        .remediation(spec.timeout_hint),
    };
    DiagnosticCheck {
        id: spec.id.to_owned(),
        category: spec.category.to_owned(),
        name: spec.name.to_owned(),
        requirement: spec.requirement,
        status: outcome.status,
        version: outcome.version,
        summary: outcome.summary,
        detail: outcome.detail,
        remediation: outcome.remediation,
        duration_ms: elapsed_ms(started),
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum BusKind {
    Session,
    System,
}

impl BusKind {
    pub(super) async fn connect(self) -> Result<Connection, String> {
        let res = match self {
            Self::Session => Connection::session().await,
            Self::System => Connection::system().await,
        };
        res.map_err(|err| err.to_string())
    }
}

pub(super) async fn dbus_owner_check(
    bus: BusKind,
    name: &str,
) -> Result<(Connection, bool), String> {
    let conn = bus.connect().await?;
    let dbus = DBusProxy::new(&conn).await.map_err(|err| err.to_string())?;
    let bus_name = BusName::try_from(name).map_err(|err| err.to_string())?;
    let owned = dbus
        .name_has_owner(bus_name)
        .await
        .map_err(|err| err.to_string())?;
    Ok((conn, owned))
}

pub(super) async fn dbus_owned_services(
    conn: &Connection,
    candidates: &[(&'static str, &'static str)],
) -> Vec<&'static str> {
    let Ok(dbus) = DBusProxy::new(conn).await else {
        return Vec::new();
    };
    let mut active = Vec::new();
    for &(bus_name, label) in candidates {
        let Ok(name) = BusName::try_from(bus_name) else {
            continue;
        };
        if dbus.name_has_owner(name).await.unwrap_or(false) {
            active.push(label);
        }
    }
    active
}

pub(super) async fn dbus_name_activatable(conn: &Connection, name: &str) -> bool {
    let Ok(dbus) = DBusProxy::new(conn).await else {
        return false;
    };
    let Ok(names) = dbus.list_activatable_names().await else {
        return false;
    };
    names.iter().any(|candidate| candidate.as_str() == name)
}

#[derive(Clone, Copy, Debug)]
pub(super) struct DbusProperty<'a> {
    pub(super) destination: &'a str,
    pub(super) path: &'a str,
    pub(super) interface: &'a str,
    pub(super) property: &'a str,
}

pub(super) async fn dbus_property_string(
    conn: &Connection,
    target: DbusProperty<'_>,
) -> Option<String> {
    let proxy = PropertiesProxy::builder(conn)
        .destination(target.destination)
        .ok()?
        .path(target.path)
        .ok()?
        .build()
        .await
        .ok()?;
    let iface = InterfaceName::try_from(target.interface).ok()?;
    let value = proxy.get(iface, target.property).await.ok()?;
    let text = String::try_from(value).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

pub(super) async fn run_command_stdout(program: &Path, args: &[&str]) -> Result<String, String> {
    let output = tokio::process::Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|err| err.to_string())?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        return Err(if detail.is_empty() {
            format!("exit status {}", output.status)
        } else {
            detail.to_owned()
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[derive(Clone, Copy, Debug)]
pub(super) enum VersionFormat {
    FirstMeaningful,
    WithDigits,
    Prefixed(&'static str),
}

pub(super) async fn command_version(
    program: &Path,
    args: &[&str],
    format: VersionFormat,
) -> Option<String> {
    let out = tokio::process::Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let text = if stdout.trim().is_empty() {
        stderr.as_ref()
    } else {
        stdout.as_ref()
    };
    parse_version_line(text, format)
}

pub(super) fn parse_version_line(text: &str, format: VersionFormat) -> Option<String> {
    let line = match format {
        VersionFormat::FirstMeaningful => first_meaningful_line(text),
        VersionFormat::WithDigits => preferred_digit_version_line(text),
        VersionFormat::Prefixed(prefix) => {
            prefixed_version_line(text, prefix).or_else(|| preferred_digit_version_line(text))
        }
    }?;
    let truncated: String = line.chars().take(64).collect();
    (!truncated.is_empty()).then_some(truncated)
}

fn first_meaningful_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !is_separator_banner(line))
        .map(str::to_owned)
}

fn preferred_digit_version_line(text: &str) -> Option<String> {
    let candidates: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !is_separator_banner(line))
        .filter(|line| line.bytes().any(|b| b.is_ascii_digit()))
        .collect();
    let chosen = candidates
        .iter()
        .copied()
        .find(|line| line.starts_with("Linked with "))
        .or_else(|| candidates.first().copied())?;
    Some(chosen.to_owned())
}

fn prefixed_version_line(text: &str, prefix: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find_map(|line| line.strip_prefix(prefix))
        .map(str::trim)
        .filter(|val| !val.is_empty())
        .map(str::to_owned)
}

fn is_separator_banner(line: &str) -> bool {
    line.bytes()
        .all(|b| matches!(b, b'=' | b'-' | b'_' | b'*' | b'#' | b' ' | b'\t'))
}

pub(super) fn find_executable(name: &str, path_dirs: &[PathBuf]) -> Option<PathBuf> {
    path_dirs
        .iter()
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

pub(super) fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}
