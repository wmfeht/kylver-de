// SPDX-License-Identifier: MIT

use kylver_tokens::updates::{BuildInfo, DetectionReport, detect_install_source};

use super::{CheckStatus, DoctorCheck};

#[must_use]
pub fn check_install_source() -> Vec<DoctorCheck> {
    let build = BuildInfo::current();
    let report = detect_install_source();
    vec![build_install_source_check(&build, &report)]
}

#[must_use]
pub fn build_install_source_check(build: &BuildInfo, report: &DetectionReport) -> DoctorCheck {
    let replaced = report
        .executable
        .as_ref()
        .is_some_and(|exe| exe.replaced_on_disk);
    let updater_label = if build.updater_enabled {
        "enabled"
    } else {
        "disabled at build time"
    };
    let commit = build.short_commit().unwrap_or("unknown");
    let tag = build.release_tag.as_deref().unwrap_or("untagged");
    let detail = format!(
        "version={} tag={} commit={} kind={} updater={} source={}",
        build.version,
        tag,
        commit,
        build.build_kind.as_str(),
        updater_label,
        report.source.display_name(),
    );

    if replaced {
        return DoctorCheck {
            id: "install_source",
            category: "packaging",
            status: CheckStatus::Warn,
            summary: format!(
                "Installed via {} (binaries replaced on disk; restart pending)",
                report.source.display_name()
            ),
            detail: Some(detail),
            remediation: Some(
                "Run `systemctl --user daemon-reload && systemctl --user restart kylver-shell.service`, and log out and back in to load the updated compositor.".to_owned(),
            ),
        };
    }

    DoctorCheck {
        id: "install_source",
        category: "packaging",
        status: CheckStatus::Pass,
        summary: format!(
            "Installed via {} (v{}, updater {updater_label})",
            report.source.display_name(),
            build.version,
        ),
        detail: Some(detail),
        remediation: None,
    }
}
