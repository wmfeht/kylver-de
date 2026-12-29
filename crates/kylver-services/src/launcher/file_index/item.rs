// SPDX-License-Identifier: MIT

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::Sender,
    },
    time::Duration,
};

use unicode_normalization::UnicodeNormalization;

use super::{
    INDEX_TIME_BUDGET, INITIAL_DIRECTORY_BATCH, MAX_INDEX_DEPTH, MAX_INDEX_ENTRIES,
    MAX_PENDING_DIRECTORIES, PathMatcher, RESULT_LIMIT, SearchExclusions, SharedIndex, TextScore,
    shared::{SearchCommand, SharedIndexLease},
};

const DOTTED_I: &str = "i\u{307}";

#[must_use]
pub fn fold_for_search(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    let lower = text
        .chars()
        .map(undotted)
        .collect::<String>()
        .to_lowercase();
    lower.replace(DOTTED_I, "i").nfc().collect()
}

pub(crate) fn fold_char(c: char) -> std::char::ToLowercase {
    undotted(c).to_lowercase()
}

fn undotted(c: char) -> char {
    match c {
        'İ' | 'ı' => 'i',
        c => c,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct TraversalBudget {
    pub(super) max_entries: usize,
    pub(super) max_depth: usize,
    pub(super) time_budget: Duration,
    pub(super) initial_directory_batch: usize,
    pub(super) max_pending_directories: usize,
}

impl TraversalBudget {
    pub(super) const fn standard() -> Self {
        Self {
            max_entries: MAX_INDEX_ENTRIES,
            max_depth: MAX_INDEX_DEPTH,
            time_budget: INDEX_TIME_BUDGET,
            initial_directory_batch: INITIAL_DIRECTORY_BATCH,
            max_pending_directories: MAX_PENDING_DIRECTORIES,
        }
    }

    pub(super) fn with_limits(limits: SearchLimits) -> Self {
        Self {
            max_entries: limits.max_entries.unwrap_or(usize::MAX),
            max_depth: limits.max_depth.unwrap_or(MAX_INDEX_DEPTH),
            time_budget: limits.time_budget.unwrap_or(Duration::MAX),
            ..Self::standard()
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SearchLimits {
    pub time_budget: Option<Duration>,
    pub max_entries: Option<usize>,
    pub max_depth: Option<usize>,
}

impl Default for SearchLimits {
    fn default() -> Self {
        Self {
            time_budget: Some(INDEX_TIME_BUDGET),
            max_entries: Some(MAX_INDEX_ENTRIES),
            max_depth: Some(MAX_INDEX_DEPTH),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexedFile {
    pub path: PathBuf,
    pub name: String,
    pub parent_display: String,
    pub is_dir: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexedFileMatch {
    pub file: IndexedFile,
    pub score: i64,
    pub match_ranges: Vec<(usize, usize)>,
    pub detail_match_ranges: Vec<(usize, usize)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileIndexLimits {
    pub max_entries: usize,
    pub max_depth: usize,
    pub budget: Duration,
}

impl Default for FileIndexLimits {
    fn default() -> Self {
        Self {
            max_entries: MAX_INDEX_ENTRIES,
            max_depth: MAX_INDEX_DEPTH,
            budget: INDEX_TIME_BUDGET,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SearchItem {
    pub path: PathBuf,
    pub name: String,
    pub is_directory: bool,
    search_path: String,
    search_name_start: usize,
    root_len: usize,
    depth: u8,
}

impl SearchItem {
    pub(super) fn new(path: PathBuf, root: &Path, is_directory: bool) -> Self {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let relative = path.strip_prefix(root).unwrap_or(&path);
        let depth = relative
            .components()
            .count()
            .saturating_sub(1)
            .min(MAX_INDEX_DEPTH) as u8;
        let search_path = fold_for_search(&relative.to_string_lossy());
        let search_name_start = search_path
            .rfind(std::path::MAIN_SEPARATOR)
            .map_or(0, |pos| pos + std::path::MAIN_SEPARATOR.len_utf8());
        let root_len = if path.starts_with(root) {
            root.to_string_lossy().len()
        } else {
            0
        };
        Self {
            path,
            name,
            is_directory,
            search_path,
            search_name_start,
            root_len,
            depth,
        }
    }

    pub(super) fn from_indexed_file(file: &IndexedFile) -> Self {
        let relative = relative_from_parent(&file.parent_display, &file.name);
        let search_path = fold_for_search(&relative);
        let search_name_start = search_path
            .rfind(std::path::MAIN_SEPARATOR)
            .map_or(0, |pos| pos + std::path::MAIN_SEPARATOR.len_utf8());
        let full = file.path.to_string_lossy();
        let candidate = full.len().saturating_sub(relative.len().saturating_add(1));
        let root_len = if full.ends_with(&relative) && full.is_char_boundary(candidate) {
            candidate
        } else {
            0
        };
        let depth = relative
            .bytes()
            .filter(|&b| b == b'/')
            .count()
            .min(MAX_INDEX_DEPTH) as u8;
        Self {
            path: file.path.clone(),
            name: file.name.clone(),
            is_directory: file.is_dir,
            search_path,
            search_name_start,
            root_len,
            depth,
        }
    }

    pub(super) fn path_score(&self, matcher: &mut PathMatcher) -> Option<TextScore> {
        matcher.score(&self.search_path, self.search_name_start)
    }

    pub(super) fn search_name(&self) -> &str {
        &self.search_path[self.search_name_start..]
    }

    pub(super) fn search_path(&self) -> &str {
        &self.search_path
    }

    pub(super) fn relative_display(&self) -> String {
        let full = self.path.to_string_lossy();
        if self.root_len > 0
            && let Some(tail) = full.get(self.root_len..)
        {
            let trimmed = tail.trim_start_matches('/');
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
        full.into_owned()
    }

    pub(super) fn to_indexed_file(&self, home: Option<&Path>) -> IndexedFile {
        let parent_display = self
            .path
            .parent()
            .map_or_else(String::new, |p| format_parent_display(p, home));
        IndexedFile {
            path: self.path.clone(),
            name: self.name.clone(),
            parent_display,
            is_dir: self.is_directory,
        }
    }
}

pub(super) fn relative_from_parent(parent_display: &str, name: &str) -> String {
    if parent_display.is_empty() || parent_display == "~" {
        name.to_owned()
    } else if let Some(rest) = parent_display.strip_prefix("~/") {
        format!("{rest}/{name}")
    } else {
        format!("{}/{name}", parent_display.trim_end_matches('/'))
    }
}

pub(super) fn format_parent_display(parent: &Path, home: Option<&Path>) -> String {
    if let Some(home) = home
        && let Ok(rel) = parent.strip_prefix(home)
    {
        if rel.as_os_str().is_empty() {
            return "~".to_owned();
        }
        return format!("~/{}", rel.display());
    }
    parent.to_string_lossy().into_owned()
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SearchCoverage {
    pub entry_limit: bool,
    pub directory_limit: bool,
    pub depth_limit: bool,
    pub time_limit: bool,
    pub unreadable: bool,
}

impl SearchCoverage {
    #[must_use]
    pub fn is_partial(self) -> bool {
        self != Self::default()
    }

    #[must_use]
    pub fn summary(self) -> String {
        let reasons = [
            (self.entry_limit, "entry limit reached"),
            (self.directory_limit, "some folders were omitted"),
            (self.depth_limit, "depth limit reached"),
            (self.time_limit, "indexing time limit reached"),
            (self.unreadable, "some folders could not be read"),
        ]
        .into_iter()
        .filter(|(applies, _)| *applies)
        .map(|(_, reason)| reason)
        .collect::<Vec<_>>();
        if reasons.is_empty() {
            String::new()
        } else {
            format!("Partial search — {}", reasons.join("; "))
        }
    }
}

pub enum SearchEvent {
    Results {
        query: String,
        items: Vec<SearchItem>,
        indexing: bool,
        coverage: SearchCoverage,
        has_more: bool,
        candidates: usize,
    },
}

#[derive(Default)]
pub(super) struct WalkProgress {
    pub(super) query: String,
    pub(super) normalized_query: String,
    pub(super) matches: Vec<(i64, SearchItem)>,
    pub(super) limit: usize,
}

pub struct SearchHandle {
    pub(super) cancelled: Arc<AtomicBool>,
    pub(super) commands: Sender<SearchCommand>,
    pub(super) lease: SharedIndexLease,
    pub(super) subscriber_id: usize,
}

impl SearchHandle {
    pub fn query(&self, query: &str) {
        self.query_candidates(query, RESULT_LIMIT);
    }

    pub fn query_candidates(&self, query: &str, limit: usize) {
        let _sent = self.commands.send(SearchCommand::Query(
            query.trim().to_owned(),
            limit.clamp(1, MAX_INDEX_ENTRIES),
        ));
    }

    #[must_use]
    pub fn shared_index(&self) -> &Arc<SharedIndex> {
        self.lease.shared()
    }
}

impl Drop for SearchHandle {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        self.lease.shared().unsubscribe(self.subscriber_id);
    }
}

#[derive(Clone, Debug)]
pub struct IndexOptions {
    pub roots: Vec<PathBuf>,
    pub show_hidden: bool,
    pub exclusions: SearchExclusions,
    pub limits: SearchLimits,
}
