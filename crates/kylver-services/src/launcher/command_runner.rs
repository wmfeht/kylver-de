//! Exclusive `>` command runner launcher provider, `$PATH` executable scanner, and persistent
//! bounded MRU command history (`$XDG_STATE_HOME/kylver/command-history.json`).

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Serialize};

use crate::ServiceError;
use crate::config::{kylver_state_dir, write_file_atomic};
use crate::launcher::model::{AppBadge, DisplayRow, LauncherActionKind, MenuKind, RowSection};
use crate::launcher::provider::{SearchContext, SearchProvider};
use crate::launcher::search::fuzzy_subsequence_score;

/// Maximum number of command history entries retained in [`CommandHistoryStore`].
pub const MAX_COMMAND_HISTORY: usize = 100;

/// Stable [`SearchProvider::id`] for [`CommandRunnerProvider`].
pub const COMMAND_RUNNER_PROVIDER_ID: &str = "kylver.command-runner";

/// High-priority built-in [`SearchProvider::priority`] for [`CommandRunnerProvider`].
pub const COMMAND_RUNNER_PROVIDER_PRIORITY: u16 = 10;

const MAX_EMPTY_HISTORY_ROWS: usize = 15;
const MAX_MATCHING_HISTORY_ROWS: usize = 15;
const MAX_PATH_COMPLETIONS: usize = 12;
const PRIMARY_RUN_SCORE: i64 = -90_000;
const EMPTY_HISTORY_BASE_SCORE: i64 = -80_000;
const MATCH_HISTORY_BASE_SCORE: i64 = -50_000;
const PATH_EXACT_SCORE: i64 = 1_000;
const PATH_PREFIX_BASE_SCORE: i64 = 10_000;
const PATH_FUZZY_BASE_SCORE: i64 = 50_000;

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
        for mut entry in self.entries.drain(..) {
            let trimmed = entry.command.trim();
            if trimmed.is_empty() {
                continue;
            }
            let normalized = trimmed.to_owned();
            if seen.insert(normalized.clone()) {
                entry.command = normalized;
                entry.run_count = entry.run_count.max(1);
                cleaned.push(entry);
                if cleaned.len() >= MAX_COMMAND_HISTORY {
                    break;
                }
            }
        }
        self.entries = cleaned;
    }
}

/// Checks whether `path` resolves (following symlinks via `std::fs::metadata`) to a regular file
/// with at least one Unix execute permission bit (`mode & 0o111 != 0`).
#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    fs::metadata(path).is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111) != 0)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file())
}

/// Scans an explicit list of directories in pure Rust, returning deduplicated executable basenames
/// sorted alphabetically.
///
/// Symlinks are followed via [`std::fs::metadata`] so symlinked system binaries (e.g.
/// `/usr/bin/sh`) are indexed properly, while broken symlinks, directories, and non-executable
/// files are ignored cleanly.
#[must_use]
pub fn scan_path_executables_from(dirs: &[PathBuf]) -> Vec<String> {
    let mut names = BTreeSet::new();
    for dir in dirs {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            if name.is_empty() || names.contains(name) {
                continue;
            }
            if is_executable_file(&entry.path()) {
                names.insert(name.to_owned());
            }
        }
    }
    names.into_iter().collect()
}

fn scan_path_executables_from_os(path_var: Option<&OsStr>) -> Vec<String> {
    let Some(path_var) = path_var else {
        return Vec::new();
    };
    let dirs: Vec<PathBuf> = std::env::split_paths(path_var)
        .filter(|dir| !dir.as_os_str().is_empty())
        .collect();
    scan_path_executables_from(&dirs)
}

/// Scans directories listed in the current process `PATH` environment variable and returns
/// deduplicated executable basenames sorted alphabetically.
#[must_use]
pub fn scan_path_executables() -> Vec<String> {
    let path_var = std::env::var_os("PATH");
    scan_path_executables_from_os(path_var.as_deref())
}

/// Cached, refreshable sorted index of executable basenames discovered on `$PATH`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PathExecutableIndex {
    executables: Vec<String>,
}

impl PathExecutableIndex {
    /// Creates an index from an explicit list of executable names, deduplicating and sorting
    /// alphabetically.
    #[must_use]
    pub fn new(executables: Vec<String>) -> Self {
        let deduped: BTreeSet<String> = executables
            .into_iter()
            .filter_map(|name| {
                let trimmed = name.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            })
            .collect();
        Self {
            executables: deduped.into_iter().collect(),
        }
    }

    /// Scans `dirs` to build a deterministic [`PathExecutableIndex`].
    #[must_use]
    pub fn scan_from(dirs: &[PathBuf]) -> Self {
        Self {
            executables: scan_path_executables_from(dirs),
        }
    }

    /// Scans the current process `PATH` environment variable.
    #[must_use]
    pub fn scan_env() -> Self {
        Self {
            executables: scan_path_executables(),
        }
    }

    /// Re-scans `dirs` in place.
    pub fn refresh_from(&mut self, dirs: &[PathBuf]) {
        self.executables = scan_path_executables_from(dirs);
    }

    /// Re-scans the current process `PATH` environment variable in place.
    pub fn refresh_env(&mut self) {
        self.executables = scan_path_executables();
    }

    /// Returns the sorted, deduplicated slice of indexed executable basenames.
    #[must_use]
    pub fn executables(&self) -> &[String] {
        &self.executables
    }

    /// Returns the number of indexed executables.
    #[must_use]
    pub fn len(&self) -> usize {
        self.executables.len()
    }

    /// Returns `true` when no executables are indexed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.executables.is_empty()
    }

    /// Consumes this index and returns the sorted vector of executable basenames.
    #[must_use]
    pub fn into_vec(self) -> Vec<String> {
        self.executables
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

fn format_history_detail(entry: &CommandHistoryEntry) -> String {
    let runs = entry.run_count.max(1);
    if entry.terminal {
        format!("Recent command · Run {runs}× · Terminal")
    } else {
        format!("Recent command · Run {runs}×")
    }
}

fn history_match_tier(needle: &str, command_lower: &str) -> Option<i64> {
    if command_lower == needle {
        return Some(0);
    }
    if command_lower.starts_with(needle) {
        return Some(10);
    }
    if command_lower
        .split_whitespace()
        .any(|word| word.starts_with(needle))
    {
        return Some(18);
    }
    if command_lower.contains(needle) {
        return Some(30);
    }
    if needle.contains(char::is_whitespace)
        && needle
            .split_whitespace()
            .all(|token| command_lower.contains(token))
    {
        return Some(40);
    }
    fuzzy_subsequence_score(needle, command_lower)
}

fn history_row(idx: usize, entry: &CommandHistoryEntry, score: i64) -> DisplayRow {
    DisplayRow {
        item_id: format!("cmd.history.{idx}"),
        kind: MenuKind::Command,
        badge: AppBadge::None,
        icon: "terminal".to_owned(),
        app_icon: String::new(),
        icon_path: None,
        app_id: String::new(),
        label: entry.command.clone(),
        target: String::new(),
        detail: format_history_detail(entry),
        path: "Run Command".to_owned(),
        child_count: 0,
        action_kind: LauncherActionKind::RunCommand {
            command: entry.command.clone(),
            terminal: entry.terminal,
        },
        pinned: false,
        score,
        section: RowSection::Command,
    }
}

fn score_path_executable(needle: &str, exe_lower: &str) -> Option<i64> {
    let len_diff = i64::try_from(exe_lower.len().saturating_sub(needle.len()))
        .unwrap_or(1_000)
        .min(1_000);
    if exe_lower == needle {
        return Some(PATH_EXACT_SCORE);
    }
    if exe_lower.starts_with(needle) {
        return Some(PATH_PREFIX_BASE_SCORE.saturating_add(len_diff));
    }
    let fuzzy = fuzzy_subsequence_score(needle, exe_lower)?;
    Some(
        PATH_FUZZY_BASE_SCORE
            .saturating_add(fuzzy.saturating_mul(100))
            .saturating_add(len_diff),
    )
}

/// Builds ranked command-runner [`DisplayRow`] items for a stripped command `body` using
/// `history` and `$PATH` `executables`.
///
/// - When `body` is empty (after trimming), returns up to 15 most-recently-used entries from
///   `history`.
/// - When `body` is non-empty, always emits the primary direct-run row (`item_id: "cmd.run"`,
///   `score: -90_000`), followed by matching history entries boosted by recency and `run_count`,
///   and (when `body` is a single token containing no whitespace) up to 12 deduplicated `$PATH`
///   executable completions (prefix matches first, then fuzzy subsequence matches).
#[must_use]
pub fn build_command_runner_rows(
    body: &str,
    history: &CommandHistoryStore,
    executables: &[String],
) -> Vec<DisplayRow> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return history
            .entries
            .iter()
            .take(MAX_EMPTY_HISTORY_ROWS)
            .enumerate()
            .map(|(idx, entry)| {
                let offset = i64::try_from(idx).unwrap_or(i64::MAX / 4);
                history_row(idx, entry, EMPTY_HISTORY_BASE_SCORE.saturating_add(offset))
            })
            .collect();
    }

    let mut rows = Vec::new();

    // 1. Primary direct-run row pinned at the top of command-runner results.
    rows.push(DisplayRow {
        item_id: "cmd.run".to_owned(),
        kind: MenuKind::Command,
        badge: AppBadge::None,
        icon: "terminal".to_owned(),
        app_icon: String::new(),
        icon_path: None,
        app_id: String::new(),
        label: format!("Run `{trimmed}`"),
        target: String::new(),
        detail: "Enter to run · Shift+Enter to run in terminal".to_owned(),
        path: "Run Command".to_owned(),
        child_count: 0,
        action_kind: LauncherActionKind::RunCommand {
            command: trimmed.to_owned(),
            terminal: false,
        },
        pinned: false,
        score: PRIMARY_RUN_SCORE,
        section: RowSection::Command,
    });

    // 2. Matching history entries boosted by recency (index) and frequency (`run_count`).
    let needle = trimmed.to_lowercase();
    let mut history_matches: Vec<(i64, usize, &CommandHistoryEntry)> = Vec::new();
    for (idx, entry) in history.entries.iter().enumerate() {
        let cmd_lower = entry.command.to_lowercase();
        let Some(tier) = history_match_tier(&needle, &cmd_lower) else {
            continue;
        };
        let recency_penalty = i64::try_from(idx).unwrap_or(100).min(100) * 6;
        let freq_bonus = i64::from(entry.run_count.min(50)) * 8;
        let score = MATCH_HISTORY_BASE_SCORE
            .saturating_add(tier.saturating_mul(100))
            .saturating_add(recency_penalty)
            .saturating_sub(freq_bonus);
        history_matches.push((score, idx, entry));
    }

    history_matches.sort_by(|(score_a, idx_a, entry_a), (score_b, idx_b, entry_b)| {
        score_a
            .cmp(score_b)
            .then_with(|| idx_a.cmp(idx_b))
            .then_with(|| entry_a.command.cmp(&entry_b.command))
    });
    history_matches.truncate(MAX_MATCHING_HISTORY_ROWS);

    let mut emitted_history_commands = HashSet::with_capacity(history_matches.len());
    for (score, idx, entry) in history_matches {
        emitted_history_commands.insert(entry.command.as_str());
        rows.push(history_row(idx, entry, score));
    }

    // 3. Single-token `$PATH` executable completions (prefix first, then fuzzy subsequence).
    if !trimmed.chars().any(char::is_whitespace) {
        let mut path_candidates: Vec<(i64, &str)> = Vec::new();
        for exe in executables {
            if emitted_history_commands.contains(exe.as_str()) {
                continue;
            }
            let exe_lower = exe.to_lowercase();
            if let Some(score) = score_path_executable(&needle, &exe_lower) {
                path_candidates.push((score, exe.as_str()));
            }
        }

        path_candidates.sort_by(|(score_a, name_a), (score_b, name_b)| {
            score_a.cmp(score_b).then_with(|| {
                match name_a.to_lowercase().cmp(&name_b.to_lowercase()) {
                    Ordering::Equal => name_a.cmp(name_b),
                    other => other,
                }
            })
        });
        path_candidates.truncate(MAX_PATH_COMPLETIONS);

        for (score, exe) in path_candidates {
            rows.push(DisplayRow {
                item_id: format!("cmd.path.{exe}"),
                kind: MenuKind::Command,
                badge: AppBadge::None,
                icon: "terminal".to_owned(),
                app_icon: String::new(),
                icon_path: None,
                app_id: String::new(),
                label: exe.to_owned(),
                target: String::new(),
                detail: "Executable in $PATH · Tab to complete".to_owned(),
                path: "Run Command".to_owned(),
                child_count: 0,
                action_kind: LauncherActionKind::RunCommand {
                    command: exe.to_owned(),
                    terminal: false,
                },
                pinned: false,
                score,
                section: RowSection::Command,
            });
        }
    }

    rows.sort_by(|a, b| {
        a.score
            .cmp(&b.score)
            .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
            .then_with(|| a.item_id.cmp(&b.item_id))
    });
    rows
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
mod tests {
    use super::*;
    use crate::launcher::LauncherSnapshot;
    use crate::launcher::provider::ProviderRegistry;

    struct DummyNormalProvider;

    impl SearchProvider for DummyNormalProvider {
        fn id(&self) -> &str {
            "test.normal"
        }

        fn priority(&self) -> u16 {
            50
        }

        fn handles_query(&self, _ctx: &SearchContext<'_>) -> bool {
            true
        }

        fn query(&self, _ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
            vec![DisplayRow {
                item_id: "apps.firefox".to_owned(),
                kind: MenuKind::App,
                badge: AppBadge::None,
                icon: "app-window".to_owned(),
                app_icon: String::new(),
                icon_path: None,
                app_id: "firefox".to_owned(),
                label: "Firefox".to_owned(),
                target: String::new(),
                detail: String::new(),
                path: String::new(),
                child_count: 0,
                action_kind: LauncherActionKind::default(),
                pinned: false,
                score: -100,
                section: RowSection::Apps,
            }]
        }
    }

    #[test]
    fn parses_command_runner_prefix_queries() {
        assert_eq!(parse_command_runner_query(">"), Some(""));
        assert_eq!(parse_command_runner_query(">   "), Some(""));
        assert_eq!(parse_command_runner_query("   >  htop"), Some("htop"));
        assert_eq!(
            parse_command_runner_query("> notify-send 'hi'"),
            Some("notify-send 'hi'")
        );
        assert_eq!(parse_command_runner_query(">>"), Some(">"));
        assert_eq!(parse_command_runner_query(""), None);
        assert_eq!(parse_command_runner_query("firefox"), None);
        assert_eq!(parse_command_runner_query("2 > 1"), None);
    }

    #[test]
    fn command_history_store_deduplicates_caps_and_round_trips_atomically() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nested/state/command-history.json");

        // Missing file loads cleanly as empty store.
        let mut store = CommandHistoryStore::load_from_path(&path);
        assert!(store.is_empty());

        // Blank commands are ignored.
        assert!(!store.record("   ", false, 100));
        assert!(
            !store
                .record_and_save_to_path(&path, " \t ", false, 100)
                .expect("record blank")
        );
        assert!(!path.exists());

        // Record, deduplicate, promote to front, and update terminal/run_count/last_used_unix.
        assert!(store.record("  htop  ", true, 1_000));
        assert!(store.record("notify-send 'hi'", false, 1_005));
        assert!(store.record("htop", false, 1_010));
        assert_eq!(store.len(), 2);
        assert_eq!(
            store.entries[0],
            CommandHistoryEntry {
                command: "htop".to_owned(),
                terminal: false,
                run_count: 2,
                last_used_unix: 1_010,
            }
        );
        assert_eq!(store.entries[1].command, "notify-send 'hi'");

        // Saturation check on run_count.
        store.entries[0].run_count = u32::MAX;
        assert!(store.record("htop", true, 1_020));
        assert_eq!(store.entries[0].run_count, u32::MAX);
        assert!(store.entries[0].terminal);

        // Atomic JSON round-trip creating parent directories.
        store.save_to_path(&path).expect("save history");
        let reloaded = CommandHistoryStore::load_from_path(&path);
        assert_eq!(reloaded, store);

        // Cap at MAX_COMMAND_HISTORY (100), evicting oldest entries.
        let mut capped = CommandHistoryStore::default();
        for i in 0..(MAX_COMMAND_HISTORY + 25) {
            assert!(capped.record(&format!("cmd-{i}"), i % 2 == 0, i as u64));
        }
        assert_eq!(capped.len(), MAX_COMMAND_HISTORY);
        assert_eq!(
            capped.entries[0].command,
            format!("cmd-{}", MAX_COMMAND_HISTORY + 24)
        );
        assert_eq!(capped.entries[MAX_COMMAND_HISTORY - 1].command, "cmd-25");

        // Clear and persist.
        capped
            .clear_and_save_to_path(&path)
            .expect("clear and save history");
        assert!(capped.is_empty());
        assert!(CommandHistoryStore::load_from_path(&path).is_empty());
    }

    #[test]
    fn command_history_store_handles_corrupt_json_and_sanitizes_duplicates() {
        let dir = tempfile::tempdir().expect("tempdir");
        let corrupt = dir.path().join("corrupt.json");
        fs::write(&corrupt, "{ not valid json !!!").expect("write corrupt");
        assert!(CommandHistoryStore::load_from_path(&corrupt).is_empty());

        let dirty = dir.path().join("dirty.json");
        let payload = serde_json::json!({
            "entries": [
                { "command": "  ", "terminal": false, "run_count": 1, "last_used_unix": 1 },
                { "command": " htop ", "terminal": true, "run_count": 0, "last_used_unix": 10 },
                { "command": "htop", "terminal": false, "run_count": 9, "last_used_unix": 5 },
                { "command": "btop", "terminal": true, "run_count": 3, "last_used_unix": 9 }
            ]
        });
        fs::write(&dirty, payload.to_string()).expect("write dirty");
        let loaded = CommandHistoryStore::load_from_path(&dirty);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded.entries[0].command, "htop");
        assert_eq!(loaded.entries[0].run_count, 1);
        assert!(loaded.entries[0].terminal);
        assert_eq!(loaded.entries[1].command, "btop");
    }

    #[cfg(unix)]
    #[test]
    fn scans_path_executables_respecting_mode_bits_symlinks_and_deduplication() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = tempfile::tempdir().expect("tempdir");
        let bin_a = dir.path().join("bin_a");
        let bin_b = dir.path().join("bin_b");
        let targets = dir.path().join("targets");
        let missing = dir.path().join("does_not_exist");
        fs::create_dir_all(&bin_a).expect("mkdir bin_a");
        fs::create_dir_all(&bin_b).expect("mkdir bin_b");
        fs::create_dir_all(&targets).expect("mkdir targets");

        // Executable regular file
        let exe_foot = bin_a.join("foot");
        fs::write(&exe_foot, "#!/bin/sh\n").expect("write foot");
        fs::set_permissions(&exe_foot, fs::Permissions::from_mode(0o755)).expect("chmod foot");

        // Non-executable file (must be ignored)
        let non_exe = bin_a.join("readme.txt");
        fs::write(&non_exe, "not executable").expect("write readme");
        fs::set_permissions(&non_exe, fs::Permissions::from_mode(0o644)).expect("chmod readme");

        // Subdirectory with +x bits (must be ignored)
        let sub_dir = bin_a.join("subdir");
        fs::create_dir(&sub_dir).expect("mkdir subdir");
        fs::set_permissions(&sub_dir, fs::Permissions::from_mode(0o755)).expect("chmod subdir");

        // Duplicate executable in second dir + another unique executable
        let dup_foot = bin_b.join("foot");
        fs::write(&dup_foot, "#!/bin/sh\n").expect("write dup foot");
        fs::set_permissions(&dup_foot, fs::Permissions::from_mode(0o755)).expect("chmod dup foot");

        let exe_alpha = bin_b.join("alpha-tool");
        fs::write(&exe_alpha, "#!/bin/sh\n").expect("write alpha");
        fs::set_permissions(&exe_alpha, fs::Permissions::from_mode(0o711)).expect("chmod alpha");

        // Symlink to executable target (must be included)
        let real_sh = targets.join("dash");
        fs::write(&real_sh, "#!/bin/sh\n").expect("write dash");
        fs::set_permissions(&real_sh, fs::Permissions::from_mode(0o755)).expect("chmod dash");
        symlink(&real_sh, bin_a.join("sh")).expect("symlink sh");

        // Symlink to non-executable target (must be ignored)
        let real_doc = targets.join("doc");
        fs::write(&real_doc, "plain").expect("write doc");
        fs::set_permissions(&real_doc, fs::Permissions::from_mode(0o644)).expect("chmod doc");
        symlink(&real_doc, bin_a.join("doc-link")).expect("symlink doc-link");

        // Broken symlink (must be ignored cleanly)
        symlink(targets.join("missing-bin"), bin_b.join("broken-link")).expect("symlink broken");

        let found = scan_path_executables_from(&[bin_a.clone(), missing, bin_b.clone()]);
        assert_eq!(found, vec!["alpha-tool", "foot", "sh"]);

        let idx = PathExecutableIndex::scan_from(&[bin_a, bin_b]);
        assert_eq!(idx.len(), 3);
        assert!(!idx.is_empty());
        assert_eq!(idx.executables(), &["alpha-tool", "foot", "sh"]);
    }

    #[test]
    fn empty_command_runner_query_lists_up_to_15_mru_history_rows() {
        let mut history = CommandHistoryStore::default();
        for i in 0..20 {
            history.record(&format!("tool-{i:02}"), i == 19, 1_000 + i as u64);
        }
        // Increment run count on newest item to verify run-count + terminal formatting.
        history.record("tool-19", true, 2_000);

        let provider = CommandRunnerProvider::new(history, PathExecutableIndex::default());
        let snapshot = LauncherSnapshot::offline();
        let ctx = SearchContext::new(&snapshot, "root", ">", true, true, true);

        assert!(provider.handles_query(&ctx));
        assert!(provider.is_exclusive(&ctx));

        let rows = provider.query(&ctx);
        assert_eq!(rows.len(), 15);
        assert_eq!(rows[0].label, "tool-19");
        assert_eq!(rows[0].detail, "Recent command · Run 2× · Terminal");
        assert_eq!(rows[0].kind, MenuKind::Command);
        assert_eq!(rows[0].section, RowSection::Command);
        assert_eq!(rows[0].icon, "terminal");
        assert_eq!(
            rows[0].action_kind,
            LauncherActionKind::RunCommand {
                command: "tool-19".to_owned(),
                terminal: true,
            }
        );

        assert_eq!(rows[1].label, "tool-18");
        assert_eq!(rows[1].detail, "Recent command · Run 1×");
        assert_eq!(
            rows[1].action_kind,
            LauncherActionKind::RunCommand {
                command: "tool-18".to_owned(),
                terminal: false,
            }
        );
        assert_eq!(rows[14].label, "tool-05");
    }

    #[test]
    fn non_empty_query_ranks_direct_run_history_and_deduplicated_path_completions() {
        let mut history = CommandHistoryStore::default();
        history.record("htop -d 10", true, 1_000);
        history.record("htop", true, 1_005);
        history.record("htop", true, 1_010);
        history.record("notify-send 'hi'", false, 1_020);

        let mut path_bins: Vec<String> = (0..15).map(|i| format!("ht-tool-{i:02}")).collect();
        path_bins.push("htop".to_owned());
        path_bins.push("htop-legacy".to_owned());
        path_bins.push("firefox".to_owned());
        path_bins.push("foot".to_owned());
        let provider = CommandRunnerProvider::from_executables(history, path_bins);

        let snapshot = LauncherSnapshot::offline();
        let mut registry = ProviderRegistry::new();
        registry.register(Arc::new(DummyNormalProvider));
        registry.register(Arc::new(provider.clone()));

        // Exclusive `> ht` suppresses DummyNormalProvider and ranks direct run -> history -> $PATH.
        let ctx = SearchContext::new(&snapshot, "root", "> ht", true, true, true);
        let rows = registry.search(&ctx);
        assert!(rows.iter().all(|r| r.kind == MenuKind::Command));
        assert!(rows.iter().all(|r| r.section == RowSection::Command));

        // 1. Primary direct-run row always first at score -90_000.
        assert_eq!(rows[0].item_id, "cmd.run");
        assert_eq!(rows[0].score, -90_000);
        assert_eq!(rows[0].label, "Run `ht`");
        assert_eq!(
            rows[0].detail,
            "Enter to run · Shift+Enter to run in terminal"
        );
        assert_eq!(
            rows[0].action_kind,
            LauncherActionKind::RunCommand {
                command: "ht".to_owned(),
                terminal: false,
            }
        );

        // 2. Matching history rows follow, with more recent/frequent `htop` ahead of `htop -d 10`.
        assert_eq!(rows[1].label, "htop");
        assert_eq!(rows[1].detail, "Recent command · Run 2× · Terminal");
        assert_eq!(rows[2].label, "htop -d 10");

        // 3. `$PATH` completions deduplicate `htop` and cap at 12 rows.
        let path_rows: Vec<&DisplayRow> = rows
            .iter()
            .filter(|r| r.item_id.starts_with("cmd.path."))
            .collect();
        assert_eq!(path_rows.len(), 12);
        assert!(
            !path_rows.iter().any(|r| r.label == "htop"),
            "exact history match must not be duplicated in $PATH completions"
        );
        assert!(
            path_rows
                .iter()
                .all(|r| r.detail == "Executable in $PATH · Tab to complete")
        );

        // Fuzzy `$PATH` completion (`> ffx` -> `firefox`).
        let fuzzy_ctx = SearchContext::new(&snapshot, "root", "> ffx", true, true, true);
        let fuzzy_rows = registry.search(&fuzzy_ctx);
        assert_eq!(fuzzy_rows[0].item_id, "cmd.run");
        assert!(
            fuzzy_rows
                .iter()
                .any(|r| r.item_id == "cmd.path.firefox" && r.label == "firefox")
        );

        // Multi-token query suppresses `$PATH` completions while still showing direct run & history.
        let multi_ctx =
            SearchContext::new(&snapshot, "root", "> notify-send 'hi'", true, true, true);
        let multi_rows = registry.search(&multi_ctx);
        assert_eq!(multi_rows[0].item_id, "cmd.run");
        assert_eq!(multi_rows[0].label, "Run `notify-send 'hi'`");
        assert!(multi_rows.iter().any(|r| r.label == "notify-send 'hi'"));
        assert!(
            !multi_rows
                .iter()
                .any(|r| r.item_id.starts_with("cmd.path."))
        );

        // Disabled command runner falls back to DummyNormalProvider.
        let disabled_ctx = SearchContext::new(&snapshot, "root", "> ht", true, true, false);
        assert!(!provider.handles_query(&disabled_ctx));
        assert!(!provider.is_exclusive(&disabled_ctx));
        let fallback_rows = registry.search(&disabled_ctx);
        assert_eq!(fallback_rows.len(), 1);
        assert_eq!(fallback_rows[0].item_id, "apps.firefox");
    }
}
