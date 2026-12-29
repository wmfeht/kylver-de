// SPDX-License-Identifier: MIT

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc::Receiver},
    time::Duration,
};

use crate::launcher::model::{DisplayRow, LauncherActionKind, MenuKind, RowSection};

pub mod exclusions;
mod item;
pub mod path_match;
mod refresh;
mod scoring;
mod session;
mod shared;
mod walk;

pub use exclusions::SearchExclusions;
pub(crate) use item::fold_char;
pub use item::{
    FileIndexLimits, IndexOptions, IndexedFile, IndexedFileMatch, SearchCoverage, SearchEvent,
    SearchHandle, SearchItem, SearchLimits, fold_for_search,
};
use item::{TraversalBudget, WalkProgress};
pub use path_match::{Frecency, PathMatcher, PathQuery, SplitHighlights, TextScore};
pub use refresh::refresh_search_indexes_for_directory;
pub(crate) use shared::SearchCommand;
pub use shared::SharedIndex;
pub(crate) use shared::SharedIndexLease;

pub const RESULT_LIMIT: usize = 100;
pub const PUBLISH_INTERVAL: Duration = Duration::from_millis(50);
pub const MIN_REFRESH_INTERVAL: Duration = Duration::from_secs(1);

pub const MAX_INDEX_ENTRIES: usize = 200_000;
pub const MAX_INDEX_DEPTH: usize = 64;
pub const INDEX_TIME_BUDGET: Duration = Duration::from_secs(10);
pub const INITIAL_DIRECTORY_BATCH: usize = 1;
pub const MAX_PENDING_DIRECTORIES: usize = 4_096;

pub const DEFAULT_FILE_INDEX_MAX_ENTRIES: usize = MAX_INDEX_ENTRIES;
pub const DEFAULT_FILE_INDEX_MAX_DEPTH: usize = MAX_INDEX_DEPTH;
pub const DEFAULT_FILE_INDEX_BUDGET: Duration = INDEX_TIME_BUDGET;

// Keep tool configuration searchable while pruning generated subtrees.
pub const GENERATED_TREE_GLOBS: [&str; 14] = [
    "!**/.cache/",
    "!**/.cargo/registry/",
    "!**/.cargo/git/",
    "!**/.rustup/downloads/",
    "!**/.gradle/caches/",
    "!**/.gradle/wrapper/dists/",
    "!**/.m2/repository/",
    "!**/.npm/_cacache/",
    "!**/.bun/install/cache/",
    "!**/go/pkg/mod/",
    "!**/node_modules/",
    "!**/target/",
    "!**/.venv/",
    "!**/__pycache__/",
];

#[must_use]
pub fn index_paths(
    root: PathBuf,
    show_hidden: bool,
    frecency: Frecency,
    limits: SearchLimits,
) -> (SearchHandle, Receiver<SearchEvent>) {
    index_paths_with_options(
        IndexOptions {
            roots: vec![root],
            show_hidden,
            exclusions: SearchExclusions::default(),
            limits,
        },
        frecency,
    )
}

#[must_use]
pub fn index_paths_with_options(
    options: IndexOptions,
    frecency: Frecency,
) -> (SearchHandle, Receiver<SearchEvent>) {
    let lease = open_shared_index(options);
    session::start_search_session(lease, scoring::SearchScorer::paths(Arc::new(frecency)))
}

pub(crate) fn open_shared_index(options: IndexOptions) -> SharedIndexLease {
    let key = shared::IndexKey {
        target: refresh::RefreshTarget::new(
            options.roots,
            options.show_hidden,
            &options.exclusions,
        ),
        limits: options.limits,
    };
    SharedIndexLease::adopt(shared_index(key))
}

fn shared_index(key: shared::IndexKey) -> Arc<SharedIndex> {
    let registry = shared::SHARED_INDEXES.get_or_init(|| Mutex::new(Vec::new()));
    let mut registry = shared::lock_registry(registry);
    let shared = registry
        .iter()
        .filter(|(candidate, _)| candidate == &key)
        .filter_map(|(_, index)| index.upgrade())
        .find(|index| index.try_acquire());
    if let Some(index) = shared {
        return index;
    }
    let index = Arc::new(SharedIndex::new());
    registry.push((key.clone(), Arc::downgrade(&index)));
    refresh::start_indexer(
        index.clone(),
        key.target,
        TraversalBudget::with_limits(key.limits),
    );
    index
}

#[derive(Clone, Debug)]
enum FileIndexStorage {
    Static {
        items: Arc<Vec<SearchItem>>,
        coverage: SearchCoverage,
    },
    Live {
        shared: Arc<SharedIndex>,
        revision: usize,
        entry_count: usize,
        indexing: bool,
        coverage: SearchCoverage,
    },
}

impl PartialEq for FileIndexStorage {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Static {
                    items: a,
                    coverage: ca,
                },
                Self::Static {
                    items: b,
                    coverage: cb,
                },
            ) => ca == cb && (Arc::ptr_eq(a, b) || a == b),
            (
                Self::Live {
                    shared: a,
                    revision: ra,
                    entry_count: ea,
                    indexing: ia,
                    coverage: ca,
                },
                Self::Live {
                    shared: b,
                    revision: rb,
                    entry_count: eb,
                    indexing: ib,
                    coverage: cb,
                },
            ) => Arc::ptr_eq(a, b) && ra == rb && ea == eb && ia == ib && ca == cb,
            _ => false,
        }
    }
}

impl Eq for FileIndexStorage {}

#[derive(Clone, Debug)]
pub struct FileIndex {
    storage: FileIndexStorage,
    home: Option<PathBuf>,
    frecency: Arc<Frecency>,
}

impl Default for FileIndex {
    fn default() -> Self {
        Self::empty()
    }
}

impl PartialEq for FileIndex {
    fn eq(&self, other: &Self) -> bool {
        self.storage == other.storage && self.home == other.home
    }
}

impl Eq for FileIndex {}

impl FileIndex {
    #[must_use]
    pub fn empty() -> Self {
        Self {
            storage: FileIndexStorage::Static {
                items: Arc::new(Vec::new()),
                coverage: SearchCoverage::default(),
            },
            home: None,
            frecency: Arc::new(Frecency::default()),
        }
    }

    #[must_use]
    pub fn from_shared(
        shared: Arc<SharedIndex>,
        home: Option<PathBuf>,
        frecency: Frecency,
    ) -> Self {
        let state = shared
            .state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let storage = FileIndexStorage::Live {
            shared: shared.clone(),
            revision: state.revision,
            entry_count: state.items.len(),
            indexing: state.indexing,
            coverage: state.coverage,
        };
        drop(state);
        Self {
            storage,
            home,
            frecency: Arc::new(frecency),
        }
    }

    #[must_use]
    pub fn with_frecency(mut self, frecency: Frecency) -> Self {
        self.frecency = Arc::new(frecency);
        self
    }

    #[must_use]
    pub fn entries(&self) -> Vec<IndexedFile> {
        let home = self.home.as_deref();
        match &self.storage {
            FileIndexStorage::Static { items, .. } => items
                .iter()
                .map(|item| item.to_indexed_file(home))
                .collect(),
            FileIndexStorage::Live { shared, .. } => {
                let state = shared
                    .state
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state
                    .items
                    .iter()
                    .map(|item| item.to_indexed_file(home))
                    .collect()
            }
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        match &self.storage {
            FileIndexStorage::Static { items, .. } => items.len(),
            FileIndexStorage::Live { entry_count, .. } => *entry_count,
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[must_use]
    pub fn is_indexing(&self) -> bool {
        match &self.storage {
            FileIndexStorage::Static { .. } => false,
            FileIndexStorage::Live { indexing, .. } => *indexing,
        }
    }

    #[must_use]
    pub fn coverage(&self) -> SearchCoverage {
        match &self.storage {
            FileIndexStorage::Static { coverage, .. } | FileIndexStorage::Live { coverage, .. } => {
                *coverage
            }
        }
    }

    #[must_use]
    pub fn is_truncated(&self) -> bool {
        self.coverage().is_partial()
    }

    #[must_use]
    pub fn from_entries(entries: Vec<IndexedFile>) -> Self {
        let items = entries.iter().map(SearchItem::from_indexed_file).collect();
        Self {
            storage: FileIndexStorage::Static {
                items: Arc::new(items),
                coverage: SearchCoverage::default(),
            },
            home: None,
            frecency: Arc::new(Frecency::default()),
        }
    }

    #[must_use]
    pub fn scan_roots(roots: &[PathBuf], home: Option<&Path>, limits: &FileIndexLimits) -> Self {
        Self::scan_roots_with_exclusions(roots, home, limits, &SearchExclusions::default())
    }

    #[must_use]
    pub fn scan_roots_with_exclusions(
        roots: &[PathBuf],
        home: Option<&Path>,
        limits: &FileIndexLimits,
        exclusions: &SearchExclusions,
    ) -> Self {
        let index = SharedIndex::new();
        let spec = walk::WalkSpec {
            roots: roots.to_vec(),
            show_hidden: false,
            budget: TraversalBudget {
                max_entries: limits.max_entries,
                max_depth: limits.max_depth,
                time_budget: limits.budget,
                initial_directory_batch: INITIAL_DIRECTORY_BATCH,
                max_pending_directories: MAX_PENDING_DIRECTORIES,
            },
            exclusions: exclusions.clone(),
        };
        walk::build_index(&index, spec);
        let state = index
            .state
            .into_inner()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Self {
            storage: FileIndexStorage::Static {
                items: Arc::new(state.items),
                coverage: state.coverage,
            },
            home: home.map(Path::to_path_buf),
            frecency: Arc::new(Frecency::default()),
        }
    }

    #[must_use]
    pub fn search(&self, query: &str, limit: usize) -> Vec<IndexedFileMatch> {
        self.search_with_frecency(query, limit, &self.frecency)
    }

    #[must_use]
    pub fn search_with_frecency(
        &self,
        query: &str,
        limit: usize,
        frecency: &Frecency,
    ) -> Vec<IndexedFileMatch> {
        if limit == 0 {
            return Vec::new();
        }
        let trimmed = query.trim();
        let home = self.home.as_deref();
        match &self.storage {
            FileIndexStorage::Static { items, .. } => search_items(SearchParams {
                items,
                trimmed,
                limit,
                home,
                frecency,
                check_present: false,
            }),
            FileIndexStorage::Live { shared, .. } => {
                let state = shared
                    .state
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                search_items(SearchParams {
                    items: &state.items,
                    trimmed,
                    limit,
                    home,
                    frecency,
                    check_present: true,
                })
            }
        }
    }

    #[must_use]
    pub fn search_rows(&self, provider_id: &str, query: &str, limit: usize) -> Vec<DisplayRow> {
        self.search(query, limit)
            .into_iter()
            .map(|hit| match_to_display_row(provider_id, hit))
            .collect()
    }
}

pub(crate) struct RecentFileMatch {
    pub(crate) score: TextScore,
    pub(crate) match_ranges: Vec<(usize, usize)>,
    pub(crate) detail_match_ranges: Vec<(usize, usize)>,
}

pub(crate) fn match_file_display(
    matcher: &mut PathMatcher,
    parent_display: &str,
    name: &str,
) -> Option<RecentFileMatch> {
    let relative = item::relative_from_parent(parent_display, name);
    let search_path = fold_for_search(&relative);
    let search_name_start = search_path
        .rfind(std::path::MAIN_SEPARATOR)
        .map_or(0, |pos| pos + std::path::MAIN_SEPARATOR.len_utf8());
    let score = matcher.score(&search_path, search_name_start)?;
    let highlights = matcher.highlight_split(&relative, parent_display);
    Some(RecentFileMatch {
        score,
        match_ranges: highlights.name,
        detail_match_ranges: highlights.detail,
    })
}

fn match_to_display_row(provider_id: &str, hit: IndexedFileMatch) -> DisplayRow {
    DisplayRow {
        provider_id: provider_id.to_owned(),
        item_id: format!("file.{}", hit.file.path.display()),
        kind: MenuKind::RecentFile,
        badge: crate::launcher::model::AppBadge::None,
        icon: if hit.file.is_dir {
            "folder".to_owned()
        } else {
            "file-text".to_owned()
        },
        app_icon: String::new(),
        icon_path: None,
        app_id: String::new(),
        label: hit.file.name.clone(),
        original_label: hit.file.name,
        icon_override: None,
        color_override: None,
        target: String::new(),
        detail: hit.file.parent_display,
        path: hit.file.path.to_string_lossy().into_owned(),
        child_count: 0,
        action_kind: LauncherActionKind::OpenFile {
            path: hit.file.path,
        },
        pinned: false,
        score: hit.score,
        section: RowSection::Recent,
        match_ranges: hit.match_ranges,
        detail_match_ranges: hit.detail_match_ranges,
        last_launched: None,
    }
}

struct SearchParams<'a> {
    items: &'a [SearchItem],
    trimmed: &'a str,
    limit: usize,
    home: Option<&'a Path>,
    frecency: &'a Frecency,
    check_present: bool,
}

fn search_items(params: SearchParams<'_>) -> Vec<IndexedFileMatch> {
    if params.trimmed.is_empty() {
        return empty_query_matches(&params);
    }
    let normalized = fold_for_search(params.trimmed);
    let scorer = scoring::SearchScorer::paths(Arc::new(params.frecency.clone()));
    let ranked = scoring::score_index_with_limit(params.items, &normalized, &scorer, params.limit);
    let mut matcher = PathMatcher::new(&PathQuery::parse(&normalized));
    ranked
        .into_iter()
        .filter(|(_, item)| !params.check_present || session::search_path_present(&item.path))
        .map(|(rank, item)| build_file_match(item, rank, params.home, &mut matcher))
        .collect()
}

fn empty_query_matches(params: &SearchParams<'_>) -> Vec<IndexedFileMatch> {
    let mut out: Vec<IndexedFileMatch> = params
        .items
        .iter()
        .filter(|item| !params.check_present || session::search_path_present(&item.path))
        .map(|item| IndexedFileMatch {
            file: item.to_indexed_file(params.home),
            score: -i64::from(item.is_directory),
            match_ranges: Vec::new(),
            detail_match_ranges: Vec::new(),
        })
        .collect();
    out.sort_by(|a, b| {
        a.score
            .cmp(&b.score)
            .then_with(|| a.file.name.to_lowercase().cmp(&b.file.name.to_lowercase()))
            .then_with(|| a.file.path.cmp(&b.file.path))
    });
    out.truncate(params.limit);
    out
}

fn build_file_match(
    item: SearchItem,
    rank: i64,
    home: Option<&Path>,
    matcher: &mut PathMatcher,
) -> IndexedFileMatch {
    let file = item.to_indexed_file(home);
    let relative = item.relative_display();
    let highlights = matcher.highlight_split(&relative, &file.parent_display);
    IndexedFileMatch {
        file,
        // Kylver sorts DisplayRow.score ascending (lower sorts first).
        score: -rank,
        match_ranges: highlights.name,
        detail_match_ranges: highlights.detail,
    }
}

#[cfg(test)]
mod tests;
