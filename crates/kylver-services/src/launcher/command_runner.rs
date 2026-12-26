// SPDX-License-Identifier: MIT

mod executables;
mod rows;

pub use executables::{PathExecutableIndex, scan_path_executables, scan_path_executables_from};
pub use rows::build_command_runner_rows;
pub(crate) use rows::score_path_executable;

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};

use crate::ServiceError;
use crate::config::{kylver_state_dir, write_file_atomic};
use crate::launcher::model::DisplayRow;
use crate::launcher::provider::{SearchContext, SearchProvider};

pub const MAX_COMMAND_HISTORY: usize = 100;

pub const COMMAND_RUNNER_PROVIDER_ID: &str = "kylver.command-runner";

pub const COMMAND_RUNNER_PROVIDER_PRIORITY: u16 = 10;

#[must_use]
pub fn default_command_history_path() -> Option<PathBuf> {
    kylver_state_dir().map(|dir| dir.join("command-history.json"))
}

const fn default_run_count() -> u32 {
    1
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandHistoryEntry {
    pub command: String,
    #[serde(default)]
    pub terminal: bool,
    #[serde(default = "default_run_count")]
    pub run_count: u32,
    #[serde(default)]
    pub last_used_unix: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandHistoryStore {
    #[serde(default)]
    pub entries: Vec<CommandHistoryEntry>,
}

impl CommandHistoryStore {
    #[must_use]
    pub fn load_from_path(path: &Path) -> Self {
        let raw = match fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to read command-history.json; falling back to empty history"
                );
                return Self::default();
            }
        };

        match serde_json::from_str::<Self>(&raw) {
            Ok(mut store) => {
                store.sanitize();
                store
            }
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to parse command-history.json; falling back to empty history"
                );
                Self::default()
            }
        }
    }

    #[must_use]
    pub fn load() -> Self {
        default_command_history_path()
            .map_or_else(Self::default, |path| Self::load_from_path(&path))
    }

    pub fn save_to_path(&self, path: &Path) -> Result<(), ServiceError> {
        let mut body = serde_json::to_string_pretty(self)?;
        if !body.ends_with('\n') {
            body.push('\n');
        }
        write_file_atomic(path, body.as_bytes())
    }

    pub fn save(&self) -> Result<(), ServiceError> {
        let path = default_command_history_path().ok_or_else(|| {
            ServiceError::Config(
                "unable to resolve XDG state directory for command-history.json".to_owned(),
            )
        })?;
        self.save_to_path(&path)
    }

    pub fn record(&mut self, command: &str, terminal: bool, now_unix: u64) -> bool {
        let trimmed = command.trim();
        if trimmed.is_empty() {
            return false;
        }

        if let Some(pos) = self.entries.iter().position(|e| e.command == trimmed) {
            let mut existing = self.entries.remove(pos);
            existing.terminal = terminal;
            existing.run_count = existing.run_count.saturating_add(1);
            existing.last_used_unix = now_unix;
            self.entries.insert(0, existing);
        } else {
            self.entries.insert(
                0,
                CommandHistoryEntry {
                    command: trimmed.to_owned(),
                    terminal,
                    run_count: 1,
                    last_used_unix: now_unix,
                },
            );
        }

        self.entries.truncate(MAX_COMMAND_HISTORY);
        true
    }

    pub fn record_and_save_to_path(
        &mut self,
        path: &Path,
        command: &str,
        terminal: bool,
        now_unix: u64,
    ) -> Result<bool, ServiceError> {
        if !self.record(command, terminal, now_unix) {
            return Ok(false);
        }
        self.save_to_path(path)?;
        Ok(true)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn clear_and_save_to_path(&mut self, path: &Path) -> Result<(), ServiceError> {
        self.clear();
        self.save_to_path(path)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn sanitize(&mut self) {
        let mut seen = HashSet::with_capacity(self.entries.len());
        let mut cleaned = Vec::with_capacity(self.entries.len().min(MAX_COMMAND_HISTORY));
        for entry in self.entries.drain(..) {
            let Some(entry) = entry.sanitized(&mut seen) else {
                continue;
            };
            cleaned.push(entry);
            if cleaned.len() >= MAX_COMMAND_HISTORY {
                break;
            }
        }
        self.entries = cleaned;
    }
}

impl CommandHistoryEntry {
    fn sanitized(mut self, seen: &mut HashSet<String>) -> Option<Self> {
        let trimmed = self.command.trim();
        if trimmed.is_empty() {
            return None;
        }
        let normalized = trimmed.to_owned();
        if !seen.insert(normalized.clone()) {
            return None;
        }
        self.command = normalized;
        self.run_count = self.run_count.max(1);
        Some(self)
    }
}

#[must_use]
pub fn parse_command_runner_query(raw: &str) -> Option<&str> {
    raw.trim_start().strip_prefix('>').map(str::trim_start)
}

#[derive(Clone, Debug, Default)]
pub struct CommandRunnerProvider {
    history: Arc<RwLock<CommandHistoryStore>>,
    executables: Arc<RwLock<PathExecutableIndex>>,
    read_from_snapshot: bool,
}

impl CommandRunnerProvider {
    #[must_use]
    pub fn new(history: CommandHistoryStore, executables: PathExecutableIndex) -> Self {
        Self {
            history: Arc::new(RwLock::new(history)),
            executables: Arc::new(RwLock::new(executables)),
            read_from_snapshot: false,
        }
    }

    #[must_use]
    pub fn from_executables(history: CommandHistoryStore, executables: Vec<String>) -> Self {
        Self::new(history, PathExecutableIndex::new(executables))
    }

    #[must_use]
    pub fn from_env() -> Self {
        Self::new(CommandHistoryStore::load(), PathExecutableIndex::scan_env())
    }

    #[must_use]
    pub fn from_snapshot() -> Self {
        Self {
            history: Arc::new(RwLock::new(CommandHistoryStore::default())),
            executables: Arc::new(RwLock::new(PathExecutableIndex::default())),
            read_from_snapshot: true,
        }
    }

    #[must_use]
    pub const fn with_shared(
        history: Arc<RwLock<CommandHistoryStore>>,
        executables: Arc<RwLock<PathExecutableIndex>>,
    ) -> Self {
        Self {
            history,
            executables,
            read_from_snapshot: false,
        }
    }

    pub fn set_history(&self, history: CommandHistoryStore) {
        let mut guard = self
            .history
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = history;
    }

    pub fn set_executables(&self, executables: PathExecutableIndex) {
        let mut guard = self
            .executables
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = executables;
    }

    #[must_use]
    pub fn history_snapshot(&self) -> CommandHistoryStore {
        self.history
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    #[must_use]
    pub fn executables_snapshot(&self) -> PathExecutableIndex {
        self.executables
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl SearchProvider for CommandRunnerProvider {
    fn id(&self) -> &str {
        COMMAND_RUNNER_PROVIDER_ID
    }

    fn priority(&self) -> u16 {
        COMMAND_RUNNER_PROVIDER_PRIORITY
    }

    fn is_built_in(&self) -> bool {
        true
    }

    fn participates_in_general_search(&self) -> bool {
        false
    }

    fn predicates(&self) -> Vec<kylver_luau::NormalizedPredicate> {
        kylver_luau::NormalizedPredicate::prefix(">")
            .into_iter()
            .collect()
    }

    fn handles_query(&self, ctx: &SearchContext<'_>) -> bool {
        ctx.enable_command_runner && parse_command_runner_query(ctx.trimmed_query).is_some()
    }

    fn is_exclusive(&self, ctx: &SearchContext<'_>) -> bool {
        self.handles_query(ctx)
    }

    fn query(&self, ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
        if !ctx.enable_command_runner {
            return Vec::new();
        }
        let Some(body) = parse_command_runner_query(ctx.trimmed_query) else {
            return Vec::new();
        };
        if self.read_from_snapshot {
            return build_command_runner_rows(
                body,
                &ctx.snapshot.command_history,
                &ctx.snapshot.path_executables,
            );
        }
        let history = self
            .history
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let executables = self
            .executables
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        build_command_runner_rows(body, &history, executables.executables())
    }
}

#[cfg(test)]
mod tests;
