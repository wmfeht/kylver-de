// SPDX-License-Identifier: MIT

use std::io::{self, ErrorKind};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::Path;

use kylver_protocol::automation::{
    Coverage, Delivery, DoctorAutomationReport, Operation, Request, VERSION, WindowReadiness,
};
use serde_json::{Map, Value, json};

use super::{CheckStatus, DoctorCheck, DoctorContext, DoctorReport};
use crate::drive::{hello, transport::Connection};

pub fn report(ctx: &DoctorContext) -> DoctorReport {
    match probe(ctx.broker_path.as_deref()) {
        Ok(report) => report,
        Err(error) => {
            let (status, message) = match error.kind() {
                ErrorKind::NotFound | ErrorKind::ConnectionRefused => (
                    CheckStatus::Warn,
                    "Broker unavailable. Check kylver-broker.service.",
                ),
                ErrorKind::PermissionDenied => (
                    CheckStatus::Fail,
                    "Broker requires a private directory (0700) and socket (0600).",
                ),
                _ => (
                    CheckStatus::Fail,
                    "Broker protocol or readiness check failed.",
                ),
            };
            DoctorReport::from_checks(vec![check("automation.broker", status, message.into())])
        }
    }
}

fn probe(path: Option<&Path>) -> io::Result<DoctorReport> {
    let path = path.ok_or(ErrorKind::NotFound)?;
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .symlink_metadata()?;
    if !dir.is_dir() || dir.permissions().mode() & 0o777 != 0o700 {
        return Err(ErrorKind::PermissionDenied.into());
    }
    let socket = path.symlink_metadata()?;
    if !socket.file_type().is_socket() || socket.permissions().mode() & 0o777 != 0o600 {
        return Err(ErrorKind::PermissionDenied.into());
    }
    let mut connection = Connection::open(path)?;
    let mut handshake = hello();
    handshake
        .args
        .insert("client_name".into(), json!("kylverctl doctor --automation"));
    let response = connection
        .probe(&handshake)
        .map_err(|_| ErrorKind::InvalidData)?;
    if !response.ok {
        return Err(ErrorKind::InvalidData.into());
    }
    if response.fields.get("session") == Some(&json!("driver-probe")) {
        return fixture_report(&response.fields);
    }
    let request = Request {
        id: 2.into(),
        op: Operation::DoctorAutomation,
        args: Map::new(),
    };
    let reply = connection
        .probe(&request)
        .map_err(|_| ErrorKind::InvalidData)?;
    let report: DoctorAutomationReport =
        serde_json::from_value(Value::Object(reply.fields)).map_err(|_| ErrorKind::InvalidData)?;
    if !reply.ok || report.version != VERSION {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(checks(report))
}

fn fixture_report(fields: &Map<String, Value>) -> io::Result<DoctorReport> {
    let environment = fields.get("environment").and_then(Value::as_str);
    let Some(mode @ ("offline" | "isolated")) = environment else {
        return Err(ErrorKind::InvalidData.into());
    };
    if fields.get("isolation") != Some(&json!(mode)) || fields.get("granted") != Some(&json!([])) {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(DoctorReport::from_checks(vec![check(
        "automation.fixture",
        CheckStatus::Pass,
        format!(
            "{mode} development driver is listening. Start the fixture with drive --socket PATH --stdio and hello."
        ),
    )]))
}

fn check(id: &'static str, status: CheckStatus, summary: String) -> DoctorCheck {
    DoctorCheck {
        id,
        category: "automation",
        status,
        summary,
        detail: None,
        remediation: None,
    }
}

fn ready(available: bool) -> CheckStatus {
    if available {
        CheckStatus::Pass
    } else {
        CheckStatus::Warn
    }
}

fn windows(windows: &[WindowReadiness]) -> DoctorCheck {
    let mut result = check(
        "automation.windows",
        CheckStatus::Pass,
        format!("{} granted windows", windows.len()),
    );
    for window in windows {
        if window.coverage != Coverage::Complete || !window.bounds_usable {
            result.status = CheckStatus::Warn;
        }
        if window.coverage == Coverage::FrameOnly
            && window.app_id.as_ref().is_some_and(|app| {
                let app = app.to_lowercase();
                ["chromium", "chrome", "electron"]
                    .iter()
                    .any(|name| app.contains(name))
            })
        {
            result.remediation = Some(
                "Consider --force-renderer-accessibility when starting Chromium or Electron."
                    .into(),
            );
        }
    }
    result.detail = Some(json!(windows).to_string());
    result
}

fn checks(data: DoctorAutomationReport) -> DoctorReport {
    let input = match (data.foreground_input, data.physical_abort) {
        (true, false) => CheckStatus::Fail,
        (false, _) => CheckStatus::Warn,
        (true, true) => CheckStatus::Pass,
    };
    let file = data.delivery_modes.contains(&Delivery::File);
    let delivery = if file && !data.private_exports {
        CheckStatus::Fail
    } else {
        ready(!data.delivery_modes.is_empty())
    };
    let mut report = DoctorReport::from_checks(vec![
        check(
            "automation.broker",
            CheckStatus::Pass,
            format!(
                "Protocol v{} with {} isolation",
                data.version,
                json!(data.isolation)
            ),
        ),
        check(
            "automation.grants",
            CheckStatus::Pass,
            format!(
                "{} capabilities, session expires in {} s",
                data.granted.len(),
                data.expires_in_s
            ),
        ),
        check(
            "automation.atspi",
            ready(data.atspi_bus && data.atspi_registry),
            format!(
                "AT-SPI bus reachable {}, registry reachable {}",
                data.atspi_bus, data.atspi_registry
            ),
        ),
        check(
            "automation.delivery",
            delivery,
            format!(
                "Image modes {}, inline limit {} bytes, private exports {}",
                json!(data.delivery_modes),
                data.max_inline_png_bytes,
                data.private_exports
            ),
        ),
        check(
            "automation.input",
            input,
            format!(
                "Foreground input enabled {}, physical stop ready {}",
                data.foreground_input, data.physical_abort
            ),
        ),
        windows(&data.windows),
    ]);
    report.automation = Some(Box::new(data));
    report
}
