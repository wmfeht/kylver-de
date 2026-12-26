// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_luau::{NormalizedPredicate, PredicateKind};

use crate::launcher::LauncherSnapshot;
use crate::launcher::conflicts::LauncherProviderDiagnostics;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchFeatures {
    pub show_open_windows: bool,
    pub enable_calculator: bool,
    pub enable_command_runner: bool,
    pub max_recent: Option<usize>,
}

impl SearchFeatures {
    #[must_use]
    pub const fn new(
        show_open_windows: bool,
        enable_calculator: bool,
        enable_command_runner: bool,
    ) -> Self {
        Self {
            show_open_windows,
            enable_calculator,
            enable_command_runner,
            max_recent: None,
        }
    }

    #[must_use]
    pub const fn with_max_recent(mut self, max_recent: usize) -> Self {
        self.max_recent = Some(max_recent);
        self
    }
}

impl Default for SearchFeatures {
    fn default() -> Self {
        Self {
            show_open_windows: true,
            enable_calculator: true,
            enable_command_runner: true,
            max_recent: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct SearchContext<'a> {
    pub snapshot: &'a LauncherSnapshot,
    pub snapshot_arc: Option<Arc<LauncherSnapshot>>,
    pub active_menu: &'a str,
    pub raw_query: &'a str,
    pub trimmed_query: &'a str,
    pub show_open_windows: bool,
    pub enable_calculator: bool,
    pub enable_command_runner: bool,
    pub max_recent: Option<usize>,
    pub now_unix: u64,
    pub generation: u64,
}

impl<'a> SearchContext<'a> {
    #[must_use]
    pub fn new(
        snapshot: &'a LauncherSnapshot,
        active_menu: &'a str,
        raw_query: &'a str,
        features: SearchFeatures,
    ) -> Self {
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let max_recent =
            if snapshot.recent_files_status == crate::launcher::RecentFilesStatus::Disabled {
                Some(0)
            } else {
                features.max_recent
            };
        Self {
            snapshot,
            snapshot_arc: None,
            active_menu,
            raw_query,
            trimmed_query: raw_query.trim(),
            show_open_windows: features.show_open_windows,
            enable_calculator: features.enable_calculator,
            enable_command_runner: features.enable_command_runner,
            max_recent,
            now_unix,
            generation: 0,
        }
    }

    #[must_use]
    pub fn with_snapshot_arc(mut self, snapshot_arc: Arc<LauncherSnapshot>) -> Self {
        self.snapshot_arc = Some(snapshot_arc);
        self
    }

    #[must_use]
    pub const fn with_now(mut self, now_unix: u64) -> Self {
        self.now_unix = now_unix;
        self
    }

    #[must_use]
    pub const fn with_generation(mut self, generation: u64) -> Self {
        self.generation = generation;
        self
    }

    pub(crate) fn redaction_terms<'b>(
        &'b self,
        predicate: Option<&'b NormalizedPredicate>,
    ) -> Vec<&'b str> {
        let mut terms = vec![self.raw_query.trim(), self.trimmed_query];
        if let Some(body) = predicate
            .filter(|p| p.kind == PredicateKind::Prefix)
            .and_then(|p| self.trimmed_query.strip_prefix(p.value.as_str()))
        {
            terms.push(body.trim());
        }
        if let Some(body) = self.trimmed_query.strip_prefix(['>', '=', '/', '@']) {
            terms.push(body.trim());
        }
        terms
    }

    pub(super) fn record_error(
        &self,
        diag: &mut LauncherProviderDiagnostics,
        provider_id: &str,
        message: &str,
    ) {
        let terms = self.redaction_terms(None);
        diag.record_sanitized_error(provider_id, message, &terms);
    }

    #[must_use]
    pub fn feature_enabled_for(&self, provider_id: &str) -> bool {
        match provider_id {
            "kylver.open-windows" | "kylver.windows" => self.show_open_windows,
            "kylver.calculator" => self.enable_calculator,
            "kylver.command-runner" => self.enable_command_runner,
            _ => true,
        }
    }
}
