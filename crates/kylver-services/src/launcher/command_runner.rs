// SPDX-License-Identifier: MIT

//! Exclusive `>` command runner launcher provider, `$PATH` executable scanner, and persistent
//! bounded MRU command history (`$XDG_STATE_HOME/kylver/command-history.json`).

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

/// Maximum number of command history entries retained in [`CommandHistoryStore`].
pub const MAX_COMMAND_HISTORY: usize = 100;

/// Stable [`SearchProvider::id`] for [`CommandRunnerProvider`].
pub const COMMAND_RUNNER_PROVIDER_ID: &str = "kylver.command-runner";

/// High-priority built-in [`SearchProvider::priority`] for [`CommandRunnerProvider`].
pub const COMMAND_RUNNER_PROVIDER_PRIORITY: u16 = 10;

/// Resolves the default persistent command-runner history file path
/// (`$XDG_STATE_HOME/kylver/command-history.json` or
/// `~/.local/state/kylver/command-history.json`).
#[must_use]
pub fn default_command_history_path() -> Option<PathBuf> {
    kylver_state_dir().map(|dir| dir.join("command-history.json"))
}

const fn default_run_count() -> u32 {
    1
}

/// Single command line recorded by the launcher's `>` command runner.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandHistoryEntry {
    /// Trimmed command line string executed by the user.
    pub command: String,
    /// Whether the command was last run wrapped inside a terminal emulator.
    #[serde(default)]
    pub terminal: bool,
    /// Number of times this command has been executed.
    #[serde(default = "default_run_count")]
    pub run_count: u32,
    /// Unix epoch timestamp in whole seconds when this command was last executed.
    #[serde(default)]
    pub last_used_unix: u64,
}

/// Bounded most-recently-used command history persisted to `command-history.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandHistoryStore {
    /// Recorded commands in most-recently-used order (index `0` is newest, capped at
    /// [`MAX_COMMAND_HISTORY`]).
    #[serde(default)]
    pub entries: Vec<CommandHistoryEntry>,
}

impl CommandHistoryStore {
    /// Loads command history from `path`, sanitizing, deduplicating, and truncating entries to
    /// [`MAX_COMMAND_HISTORY`].
    ///
    /// Missing files, unreadable paths, and malformed JSON gracefully fall back to an empty store
    /// and never panic.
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

    /// Loads command history from [`default_command_history_path`], falling back to an empty store
    /// when the state directory cannot be resolved or the file is absent/corrupt.
    #[must_use]
    pub fn load() -> Self {
        default_command_history_path()
            .map_or_else(Self::default, |path| Self::load_from_path(&path))
    }

    /// Persists this history store as pretty-printed JSON atomically to `path`, creating missing
    /// parent directories automatically.
    ///
    /// # Errors
    /// Returns [`ServiceError::Json`] or [`ServiceError::Io`] if serialization or atomic file
    /// replacement fails.
    pub fn save_to_path(&self, path: &Path) -> Result<(), ServiceError> {
        let mut body = serde_json::to_string_pretty(self)?;
        if !body.ends_with('\n') {
            body.push('\n');
        }
        write_file_atomic(path, body.as_bytes())
    }

    /// Persists this history store atomically to [`default_command_history_path`].
    ///
    /// # Errors
    /// Returns [`ServiceError::Config`] if the XDG state directory cannot be resolved, or
    /// [`ServiceError::Json`] / [`ServiceError::Io`] if writing fails.
    pub fn save(&self) -> Result<(), ServiceError> {
        let path = default_command_history_path().ok_or_else(|| {
            ServiceError::Config(
                "unable to resolve XDG state directory for command-history.json".to_owned(),
            )
        })?;
        self.save_to_path(&path)
    }

    /// Records an execution of `command` at `now_unix`, deduplicating by trimmed command string,
    /// incrementing `run_count` with saturation, updating `terminal` and `last_used_unix`,
    /// promoting the entry to index `0`, and truncating to [`MAX_COMMAND_HISTORY`].
    ///
    /// Returns `false` and leaves the store unchanged when `command` is empty after trimming.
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

    /// Records `command` and immediately persists the updated store atomically to `path`.
    ///
    /// Returns `Ok(false)` without writing when `command` is empty after trimming.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if saving to `path` fails.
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

    /// Removes all entries from the in-memory history store.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Removes all entries and persists the cleared store atomically to `path`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if saving to `path` fails.
    pub fn clear_and_save_to_path(&mut self, path: &Path) -> Result<(), ServiceError> {
        self.clear();
        self.save_to_path(path)
    }

    /// Returns the number of stored history entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when no history entries are stored.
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

/// Parses a `>`-prefixed command-runner query.
///
/// Returns `Some(body)` (with leading whitespace after `>` stripped) when `raw.trim_start()`
/// begins with `'>'`, or `None` for normal launcher queries.
#[must_use]
pub fn parse_command_runner_query(raw: &str) -> Option<&str> {
    raw.trim_start().strip_prefix('>').map(str::trim_start)
}

/// Exclusive launcher [`SearchProvider`] implementing the `>` command runner mode with persistent
/// MRU history recall and cached `$PATH` executable completions.
#[derive(Clone, Debug, Default)]
pub struct CommandRunnerProvider {
    history: Arc<RwLock<CommandHistoryStore>>,
    executables: Arc<RwLock<PathExecutableIndex>>,
    read_from_snapshot: bool,
}

impl CommandRunnerProvider {
    /// Creates a [`CommandRunnerProvider`] populated with explicit `history` and `executables`.
    #[must_use]
    pub fn new(history: CommandHistoryStore, executables: PathExecutableIndex) -> Self {
        Self {
            history: Arc::new(RwLock::new(history)),
            executables: Arc::new(RwLock::new(executables)),
            read_from_snapshot: false,
        }
    }

    /// Creates a [`CommandRunnerProvider`] from a [`CommandHistoryStore`] and executable list.
    #[must_use]
    pub fn from_executables(history: CommandHistoryStore, executables: Vec<String>) -> Self {
        Self::new(history, PathExecutableIndex::new(executables))
    }

    /// Creates a [`CommandRunnerProvider`] initialized from the default command history path and
    /// current process `PATH`.
    #[must_use]
    pub fn from_env() -> Self {
        Self::new(CommandHistoryStore::load(), PathExecutableIndex::scan_env())
    }

    /// Creates a [`CommandRunnerProvider`] that dynamically reads
    /// [`crate::launcher::LauncherSnapshot::command_history`] and
    /// [`crate::launcher::LauncherSnapshot::path_executables`] from each [`SearchContext`].
    #[must_use]
    pub fn from_snapshot() -> Self {
        Self {
            history: Arc::new(RwLock::new(CommandHistoryStore::default())),
            executables: Arc::new(RwLock::new(PathExecutableIndex::default())),
            read_from_snapshot: true,
        }
    }

    /// Creates a [`CommandRunnerProvider`] sharing external synchronized history and `$PATH`
    /// index handles.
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

    /// Replaces the cached command history used by this provider.
    pub fn set_history(&self, history: CommandHistoryStore) {
        let mut guard = self
            .history
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = history;
    }

    /// Replaces the cached `$PATH` executable index used by this provider.
    pub fn set_executables(&self, executables: PathExecutableIndex) {
        let mut guard = self
            .executables
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = executables;
    }

    /// Returns a cloned snapshot of this provider's current [`CommandHistoryStore`].
    #[must_use]
    pub fn history_snapshot(&self) -> CommandHistoryStore {
        self.history
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns a cloned snapshot of this provider's current [`PathExecutableIndex`].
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
