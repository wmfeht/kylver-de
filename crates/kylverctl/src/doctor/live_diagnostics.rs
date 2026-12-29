// SPDX-License-Identifier: MIT

use std::path::Path;

use kylver_protocol::ipc::{
    ControlRequest, ControlResponse, DiagnosticCheck, DiagnosticReport, DiagnosticRequirement,
    DiagnosticStatus, send_request,
};

use super::CheckStatus;

pub(super) fn try_live_diagnostics(socket_path: &Path) -> Option<DiagnosticReport> {
    let response = send_request(socket_path, &ControlRequest::Diagnostics).ok()?;
    let ControlResponse::Ok {
        data: Some(data), ..
    } = response
    else {
        return None;
    };
    serde_json::from_value::<DiagnosticReport>(data).ok()
}

pub(super) fn check_status_for_probe(check: &DiagnosticCheck) -> CheckStatus {
    match (check.requirement, check.status) {
        (_, DiagnosticStatus::Ok) => CheckStatus::Pass,
        (DiagnosticRequirement::Optional, _) => CheckStatus::Warn,
        (DiagnosticRequirement::Required, _) => CheckStatus::Fail,
    }
}

pub(super) fn worst_status(report: &DiagnosticReport) -> CheckStatus {
    report
        .checks
        .iter()
        .map(check_status_for_probe)
        .max()
        .unwrap_or(CheckStatus::Pass)
}
