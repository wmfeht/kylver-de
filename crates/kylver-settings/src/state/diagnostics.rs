// SPDX-License-Identifier: MIT

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use kylver_protocol::ipc::{DiagnosticReport, RedactionContext};

use super::SettingsState;

pub const DIAGNOSTICS_COPY_KEY: &str = "system-diagnostics-copy-report";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DiagnosticsRunState {
    #[default]
    Idle,
    Running,
    Completed(DiagnosticReport),
}

pub(crate) struct SystemDiagnosticsState {
    run_state: DiagnosticsRunState,
    generation: u64,
    tx: Sender<(u64, DiagnosticReport)>,
    rx: Receiver<(u64, DiagnosticReport)>,
    #[cfg(test)]
    force_async: bool,
}

impl Default for SystemDiagnosticsState {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            run_state: DiagnosticsRunState::Idle,
            generation: 0,
            tx,
            rx,
            #[cfg(test)]
            force_async: false,
        }
    }
}

impl SettingsState {
    #[must_use]
    pub const fn system_diagnostics_state(&self) -> &DiagnosticsRunState {
        &self.hardware_ops.diagnostics.run_state
    }

    #[must_use]
    pub fn system_diagnostics_report(&self) -> Option<&DiagnosticReport> {
        match &self.hardware_ops.diagnostics.run_state {
            DiagnosticsRunState::Completed(report) => Some(report),
            DiagnosticsRunState::Idle | DiagnosticsRunState::Running => None,
        }
    }

    #[must_use]
    pub fn has_pending_diagnostics_run(&self) -> bool {
        matches!(
            self.hardware_ops.diagnostics.run_state,
            DiagnosticsRunState::Running
        )
    }

    #[must_use]
    pub fn is_system_diagnostics_report_copied(&self) -> bool {
        self.is_network_detail_copied(DIAGNOSTICS_COPY_KEY)
    }

    #[cfg(test)]
    pub(crate) fn set_system_diagnostics_state(&mut self, state: DiagnosticsRunState) {
        self.hardware_ops.diagnostics.run_state = state;
    }

    #[cfg(test)]
    pub(crate) fn set_force_diagnostics_async(&mut self, enabled: bool) {
        self.hardware_ops.diagnostics.force_async = enabled;
    }

    pub fn run_system_diagnostics(&mut self) {
        if self.has_pending_diagnostics_run() {
            return;
        }
        #[cfg(test)]
        let run_async = self.hardware_ops.diagnostics.force_async;
        #[cfg(not(test))]
        let run_async = true;

        if !run_async {
            let report = self.host.run_system_diagnostics();
            self.hardware_ops.diagnostics.run_state = DiagnosticsRunState::Completed(report);
            return;
        }

        let diag = &mut self.hardware_ops.diagnostics;
        diag.generation = diag.generation.wrapping_add(1);
        let gen_id = diag.generation;
        diag.run_state = DiagnosticsRunState::Running;
        let tx = diag.tx.clone();
        let host = Arc::clone(&self.host);

        let spawned = thread::Builder::new()
            .name("kylver-settings-diag".to_owned())
            .spawn(move || {
                let report = catch_unwind(AssertUnwindSafe(|| host.run_system_diagnostics()))
                    .unwrap_or_else(|_| {
                        DiagnosticReport::from_checks(
                            vec![kylver_protocol::ipc::DiagnosticCheck {
                                id: "diagnostics.runner".to_owned(),
                                category: "shell".to_owned(),
                                name: "Diagnostics runner".to_owned(),
                                requirement: kylver_protocol::ipc::DiagnosticRequirement::Required,
                                status: kylver_protocol::ipc::DiagnosticStatus::Degraded,
                                version: None,
                                summary: "Diagnostics worker encountered an unexpected error"
                                    .to_owned(),
                                detail: None,
                                remediation: Some("Retry running diagnostics.".to_owned()),
                                duration_ms: 0,
                            }],
                            0,
                        )
                    });
                let _ = tx.send((gen_id, report));
            });

        if let Err(err) = spawned {
            self.hardware_ops.diagnostics.run_state = DiagnosticsRunState::Idle;
            self.save_error = Some(format!("Failed to start diagnostics: {err}"));
            self.clear_status_banner();
        }
    }

    pub fn copy_system_diagnostics_report(&mut self) -> bool {
        let Some(mut markdown) = self
            .system_diagnostics_report()
            .map(|report| report.to_sanitized_markdown(&RedactionContext::from_env()))
        else {
            return false;
        };
        let build = &self.updates.build_info;
        let commit = build.short_commit().unwrap_or("unknown");
        let updater = if !kylver_tokens::updates::updater_enabled() {
            "disabled-by-build"
        } else if self.shell_config.updates.auto_check {
            "auto-check-on"
        } else {
            "auto-check-off"
        };
        markdown.push_str(&format!(
            "\n- Version: v{} ({commit})\n- Install source: {}\n- Channel: {}\n- Updater: {updater}\n",
            build.version,
            self.updates.install_source.display_name(),
            self.updates.effective_channel.as_str(),
        ));
        self.copy_network_detail(DIAGNOSTICS_COPY_KEY, &markdown);
        true
    }

    pub(crate) fn drain_diagnostics_completions(&mut self) -> bool {
        let mut changed = false;
        while let Ok((gen_id, report)) = self.hardware_ops.diagnostics.rx.try_recv() {
            if gen_id != self.hardware_ops.diagnostics.generation {
                continue;
            }
            self.hardware_ops.diagnostics.run_state = DiagnosticsRunState::Completed(report);
            changed = true;
        }
        changed
    }
}
