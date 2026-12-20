// SPDX-License-Identifier: MIT

//! Group diagnostic checks in report order.

use std::fmt::Write as _;

use anyhow::Result;

use crate::doctor::{CheckStatus, DoctorCheck, DoctorReport};

/// Formats a [`DoctorReport`] for stdout as either pretty-printed JSON or grouped human diagnostics.
///
/// # Errors
/// Returns an error if JSON serialization fails.
pub fn format_doctor_report(report: &DoctorReport, json: bool) -> Result<String> {
    if json {
        return report.to_json_pretty();
    }

    let mut out = String::new();
    append_summary(&mut out, report);
    for checks in report.checks.chunk_by(|a, b| a.category == b.category) {
        let _ = writeln!(out, "\n[{}]", checks[0].category);
        for check in checks {
            append_check(&mut out, check);
        }
    }
    Ok(out.trim_end().to_owned())
}

fn append_summary(out: &mut String, report: &DoctorReport) {
    let mut pass_count = 0_usize;
    let mut warn_count = 0_usize;
    let mut fail_count = 0_usize;
    for check in &report.checks {
        match check.status {
            CheckStatus::Pass => pass_count += 1,
            CheckStatus::Warn => warn_count += 1,
            CheckStatus::Fail => fail_count += 1,
        }
    }

    let _ = writeln!(
        out,
        "Kylver Doctor: {} ({pass_count} pass, {warn_count} warn, {fail_count} fail)",
        report.overall.label()
    );
}

fn append_check(out: &mut String, check: &DoctorCheck) {
    let _ = writeln!(
        out,
        "  {}  {:<32}  {}",
        check.status.label(),
        check.id,
        check.summary
    );

    if check.status == CheckStatus::Pass {
        return;
    }
    append_note(out, "detail: ", check.detail.as_deref());
    append_note(out, "fix:    ", check.remediation.as_deref());
}

fn append_note(out: &mut String, label: &str, note: Option<&str>) {
    if let Some(text) = note.map(str::trim).filter(|s| !s.is_empty()) {
        let _ = writeln!(out, "        {label}{text}");
    }
}
