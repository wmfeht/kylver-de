// SPDX-License-Identifier: MIT

use std::collections::VecDeque;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::launcher::fzf::fzf_score;
use crate::launcher::model::{DisplayRow, LauncherActionKind, MenuKind, RowSection};

pub const DEFAULT_FILE_INDEX_MAX_ENTRIES: usize = 4_096;
pub const DEFAULT_FILE_INDEX_MAX_DEPTH: usize = 5;
pub const DEFAULT_FILE_INDEX_BUDGET: Duration = Duration::from_millis(250);

const SKIP_DIR_NAMES: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    "target",
    ".cache",
    ".cargo",
    ".rustup",
    ".local/share/Trash",
    "__pycache__",
];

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
            max_entries: DEFAULT_FILE_INDEX_MAX_ENTRIES,
            max_depth: DEFAULT_FILE_INDEX_MAX_DEPTH,
            budget: DEFAULT_FILE_INDEX_BUDGET,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileIndex {
    entries: Vec<IndexedFile>,
    truncated: bool,
}

impl FileIndex {
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            entries: Vec::new(),
            truncated: false,
        }
    }

    #[must_use]
    pub fn entries(&self) -> &[IndexedFile] {
        &self.entries
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[must_use]
    pub const fn is_truncated(&self) -> bool {
        self.truncated
    }

    #[must_use]
    pub fn from_entries(entries: Vec<IndexedFile>) -> Self {
        Self {
            entries,
            truncated: false,
        }
    }

    #[must_use]
    pub fn scan_roots(roots: &[PathBuf], home: Option<&Path>, limits: &FileIndexLimits) -> Self {
        let mut scanner = FileScanner {
            start: Instant::now(),
            home,
            limits,
            entries: Vec::new(),
            queue: VecDeque::new(),
            truncated: false,
        };
        for root in roots {
            scanner.enqueue_root(root);
        }
        while let Some(dir_entry) = scanner.queue.pop_front() {
            if scanner.hit_limit() {
                break;
            }
            scanner.scan_dir(dir_entry);
        }
        Self {
            entries: scanner.entries,
            truncated: scanner.truncated,
        }
    }

    #[must_use]
    pub fn search(&self, query: &str, limit: usize) -> Vec<IndexedFileMatch> {
        let trimmed = query.trim();
        let needle = trimmed.to_lowercase();
        let mut matches: Vec<IndexedFileMatch> = self
            .entries
            .iter()
            .filter_map(|file| match_indexed_file(file, trimmed, &needle))
            .collect();
        matches.sort_by(|a, b| {
            a.score
                .cmp(&b.score)
                .then_with(|| a.file.name.to_lowercase().cmp(&b.file.name.to_lowercase()))
                .then_with(|| a.file.path.cmp(&b.file.path))
        });
        matches.truncate(limit);
        matches
    }

    #[must_use]
    pub fn search_rows(&self, provider_id: &str, query: &str, limit: usize) -> Vec<DisplayRow> {
        self.search(query, limit)
            .into_iter()
            .map(|hit| DisplayRow {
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
            })
            .collect()
    }
}

struct DirCursor {
    dir: PathBuf,
    depth: usize,
    root: PathBuf,
}

struct FileScanner<'a> {
    start: Instant,
    home: Option<&'a Path>,
    limits: &'a FileIndexLimits,
    entries: Vec<IndexedFile>,
    queue: VecDeque<DirCursor>,
    truncated: bool,
}

impl FileScanner<'_> {
    fn hit_limit(&mut self) -> bool {
        let exceeded = self.entries.len() >= self.limits.max_entries
            || self.start.elapsed() >= self.limits.budget;
        if exceeded {
            self.truncated = true;
        }
        exceeded
    }

    fn enqueue_root(&mut self, root: &Path) {
        let Ok(canon) = fs::canonicalize(root) else {
            return;
        };
        if is_readable_dir(&canon) {
            self.queue.push_back(DirCursor {
                dir: canon.clone(),
                depth: 0,
                root: canon,
            });
        }
    }

    fn scan_dir(&mut self, cursor: DirCursor) {
        let Ok(read_dir) = fs::read_dir(&cursor.dir) else {
            return;
        };
        let mut children: Vec<PathBuf> =
            read_dir.filter_map(Result::ok).map(|e| e.path()).collect();
        children.sort();
        for path in children {
            if self.hit_limit() {
                break;
            }
            self.visit_path(&path, &cursor);
        }
    }

    fn visit_path(&mut self, path: &Path, cursor: &DirCursor) {
        let Some((name, is_dir)) = inspect_regular_entry(path, &cursor.root) else {
            return;
        };
        let parent_display = path
            .parent()
            .map_or_else(String::new, |p| format_parent_display(p, self.home));
        self.entries.push(IndexedFile {
            path: path.to_path_buf(),
            name,
            parent_display,
            is_dir,
        });
        if is_dir && should_descend(path, cursor.depth, self.limits.max_depth) {
            self.queue.push_back(DirCursor {
                dir: path.to_path_buf(),
                depth: cursor.depth + 1,
                root: cursor.root.clone(),
            });
        }
    }
}

fn inspect_regular_entry(path: &Path, root: &Path) -> Option<(String, bool)> {
    let meta = fs::symlink_metadata(path).ok()?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        return None;
    }
    if !ft.is_dir() && !ft.is_file() {
        return None;
    }
    if meta.mode() & 0o444 == 0 {
        return None;
    }
    let name = path.file_name()?.to_string_lossy().into_owned();
    if should_skip_name(&name, path, root) {
        return None;
    }
    Some((name, ft.is_dir()))
}

fn should_descend(path: &Path, depth: usize, max_depth: usize) -> bool {
    depth + 1 < max_depth && is_readable_dir(path)
}

fn match_indexed_file(file: &IndexedFile, trimmed: &str, needle: &str) -> Option<IndexedFileMatch> {
    if trimmed.is_empty() {
        return Some(IndexedFileMatch {
            file: file.clone(),
            score: i64::from(file.is_dir),
            match_ranges: Vec::new(),
            detail_match_ranges: Vec::new(),
        });
    }
    if let Some(hit) = fzf_score(trimmed, &file.name) {
        let tier = if file.name.to_lowercase() == needle {
            -90_000
        } else {
            -50_000
        };
        let score = tier + (29_990 - i64::from(hit.score.max(0)) * 10);
        return Some(IndexedFileMatch {
            file: file.clone(),
            score,
            match_ranges: hit.byte_ranges(&file.name),
            detail_match_ranges: Vec::new(),
        });
    }
    let hit = fzf_score(trimmed, &file.parent_display)?;
    let score = -10_000 + (29_990 - i64::from(hit.score.max(0)) * 10);
    Some(IndexedFileMatch {
        file: file.clone(),
        score,
        match_ranges: Vec::new(),
        detail_match_ranges: hit.byte_ranges(&file.parent_display),
    })
}

fn should_skip_name(name: &str, path: &Path, root: &Path) -> bool {
    if name.starts_with('.') {
        return true;
    }
    if SKIP_DIR_NAMES.contains(&name) {
        return true;
    }
    let rel = path.strip_prefix(root).unwrap_or(path);
    let rel_str = rel.to_string_lossy();
    SKIP_DIR_NAMES
        .iter()
        .any(|skip| skip.contains('/') && rel_str.ends_with(skip))
}

fn is_readable_dir(path: &Path) -> bool {
    fs::read_dir(path).is_ok()
}

fn format_parent_display(parent: &Path, home: Option<&Path>) -> String {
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
