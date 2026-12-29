// SPDX-License-Identifier: MIT

use std::{
    collections::{BinaryHeap, HashMap, HashSet, VecDeque},
    iter::Peekable,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::Instant,
};

use super::{
    GENERATED_TREE_GLOBS, PUBLISH_INTERVAL, SearchCoverage, SearchExclusions, SearchItem,
    SharedIndex, TraversalBudget, shared::unique_roots,
};

pub(super) struct WalkSpec {
    pub(super) roots: Vec<PathBuf>,
    pub(super) show_hidden: bool,
    pub(super) budget: TraversalBudget,
    pub(super) exclusions: SearchExclusions,
}

struct DirectoryTask {
    path: PathBuf,
    root: PathBuf,
    depth: usize,
    probe_only: bool,
    skipped_entries: usize,
    batch_size: usize,
    virtual_work: usize,
}

struct ScheduledDirectory {
    task: DirectoryTask,
    sequence: u64,
}

pub(super) fn build_root_overrides(root: &Path) -> ignore::overrides::Override {
    let mut overrides = ignore::overrides::OverrideBuilder::new(root);
    for generated_tree in GENERATED_TREE_GLOBS {
        overrides
            .add(generated_tree)
            .expect("valid generated-tree prune glob");
    }
    overrides.build().expect("valid generated-tree prune globs")
}

pub(super) fn directory_walker(
    path: &Path,
    overrides: &ignore::overrides::Override,
    boundaries: Arc<HashSet<PathBuf>>,
    show_hidden: bool,
) -> ignore::Walk {
    let mut builder = ignore::WalkBuilder::new(path);
    builder
        .follow_links(false)
        .standard_filters(true)
        // `standard_filters` resets hidden-file filtering and omits `.fdignore`.
        .hidden(!show_hidden)
        .add_custom_ignore_filename(".fdignore")
        .require_git(false)
        .overrides(overrides.clone())
        .max_depth(Some(1))
        // Nested roots are walked separately, never through both roots.
        .filter_entry(move |entry| {
            entry.depth() == 0
                || !(boundaries.contains(entry.path()) || is_kernel_filesystem(entry.path()))
        });
    builder.build()
}

fn is_kernel_filesystem(path: &Path) -> bool {
    ["/proc", "/sys", "/dev"]
        .iter()
        .any(|mount| path == Path::new(mount))
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum PathAdmission {
    Unique,
    Duplicate,
    EntryLimit,
}

pub(super) fn admit_path(
    indexed_paths: &mut HashSet<PathBuf>,
    path: &Path,
    max_entries: usize,
) -> PathAdmission {
    if indexed_paths.contains(path) {
        PathAdmission::Duplicate
    } else if indexed_paths.len() >= max_entries {
        PathAdmission::EntryLimit
    } else {
        indexed_paths.insert(path.to_path_buf());
        PathAdmission::Unique
    }
}

enum Halt {
    Cancelled,
    Limit,
}

type Branch = BinaryHeap<ScheduledDirectory>;

#[derive(Default)]
struct Slice {
    seen_entries: usize,
    processed_entries: usize,
    work: usize,
    children: Vec<PathBuf>,
}

struct Walk<'a> {
    index: &'a SharedIndex,
    show_hidden: bool,
    budget: TraversalBudget,
    exclusions: SearchExclusions,
    directory_batch_limit: usize,
    indexed_entries: usize,
    indexed_paths: HashSet<PathBuf>,
    pending_items: Vec<SearchItem>,
    coverage: SearchCoverage,
    last_publish: Instant,
    walk_start: Instant,
    boundaries: Arc<HashSet<PathBuf>>,
    root_overrides: HashMap<PathBuf, ignore::overrides::Override>,
    pending_branches: VecDeque<Branch>,
    pending_directory_count: usize,
    next_sequence: u64,
}

impl<'a> Walk<'a> {
    fn new(
        index: &'a SharedIndex,
        show_hidden: bool,
        budget: TraversalBudget,
        exclusions: SearchExclusions,
    ) -> Self {
        Self {
            index,
            show_hidden,
            budget: TraversalBudget {
                initial_directory_batch: budget.initial_directory_batch.max(1),
                max_pending_directories: budget.max_pending_directories.max(1),
                ..budget
            },
            exclusions,
            directory_batch_limit: (budget.max_entries / 100).clamp(1, 64),
            indexed_entries: 0,
            indexed_paths: HashSet::new(),
            pending_items: Vec::with_capacity(256),
            coverage: SearchCoverage::default(),
            last_publish: Instant::now(),
            walk_start: Instant::now(),
            boundaries: Arc::default(),
            root_overrides: HashMap::new(),
            pending_branches: VecDeque::new(),
            pending_directory_count: 0,
            next_sequence: 0,
        }
    }

    fn take_sequence(&mut self) -> u64 {
        let sequence = self.next_sequence;
        self.next_sequence = sequence.wrapping_add(1);
        sequence
    }

    fn schedule_roots(&mut self, roots: Vec<PathBuf>) {
        let roots = unique_roots(roots);
        self.boundaries = Arc::new(roots.iter().cloned().collect());
        self.root_overrides = roots
            .iter()
            .map(|root| (root.clone(), build_root_overrides(root)))
            .collect();
        for root in roots {
            self.schedule_root(root);
        }
    }

    fn schedule_root(&mut self, root: PathBuf) {
        let name = root.file_name().unwrap_or_default();
        if self.exclusions.is_excluded(&root, name, true) {
            return;
        }
        if self.pending_directory_count >= self.budget.max_pending_directories {
            self.coverage.directory_limit = true;
            return;
        }
        let task = DirectoryTask {
            path: root.clone(),
            root,
            depth: 0,
            probe_only: self.budget.max_depth == 0,
            skipped_entries: 0,
            batch_size: self.budget.initial_directory_batch,
            virtual_work: 0,
        };
        let mut branch = BinaryHeap::new();
        branch.push(ScheduledDirectory {
            task,
            sequence: self.take_sequence(),
        });
        self.pending_branches.push_back(branch);
        self.pending_directory_count += 1;
    }

    fn run(&mut self) -> Result<(), Halt> {
        while let Some(mut branch) = self.pending_branches.pop_front() {
            let Some(scheduled) = branch.pop() else {
                continue;
            };
            self.pending_directory_count = self.pending_directory_count.saturating_sub(1);
            self.visit(branch, scheduled.task)?;
        }
        Ok(())
    }

    fn requeue(&mut self, branch: Branch) {
        if !branch.is_empty() {
            self.pending_branches.push_back(branch);
        }
    }

    fn visit(&mut self, mut branch: Branch, mut directory: DirectoryTask) -> Result<(), Halt> {
        if self.index.indexing_cancelled() {
            return Err(Halt::Cancelled);
        }
        let overrides = self
            .root_overrides
            .get(&directory.root)
            .expect("root overrides");
        let mut walker = directory_walker(
            &directory.path,
            overrides,
            self.boundaries.clone(),
            self.show_hidden,
        )
        .peekable();
        let mut slice = Slice::default();
        let exhausted = self.walk_slice(&directory, &mut walker, &mut slice)?;
        // Within a branch, depth puts the continuation ahead of this slice's
        // children, but earlier slices' children retain their lower work keys.
        let resume_work = directory.virtual_work.saturating_add(slice.work);
        let children = self.schedule_children(&directory, slice.children, resume_work);
        let mut new_branches = Vec::new();
        if directory.depth == 0 {
            new_branches.extend(children.into_iter().map(|child| BinaryHeap::from([child])));
        } else {
            branch.extend(children);
        }
        if !exhausted {
            directory.skipped_entries = directory
                .skipped_entries
                .saturating_add(slice.processed_entries);
            directory.batch_size = directory.batch_size.saturating_mul(2);
            directory.virtual_work = resume_work;
            branch.push(ScheduledDirectory {
                task: directory,
                sequence: self.take_sequence(),
            });
            self.pending_directory_count += 1;
        }
        self.requeue(branch);
        self.pending_branches.extend(new_branches);
        Ok(())
    }

    fn schedule_children(
        &mut self,
        directory: &DirectoryTask,
        children: Vec<PathBuf>,
        resume_work: usize,
    ) -> Vec<ScheduledDirectory> {
        let entry_depth = directory.depth.saturating_add(1);
        children
            .into_iter()
            .map(|path| ScheduledDirectory {
                task: DirectoryTask {
                    path,
                    root: directory.root.clone(),
                    depth: entry_depth,
                    probe_only: entry_depth >= self.budget.max_depth,
                    skipped_entries: 0,
                    batch_size: self.budget.initial_directory_batch,
                    virtual_work: resume_work,
                },
                sequence: self.take_sequence(),
            })
            .collect()
    }

    fn walk_slice(
        &mut self,
        directory: &DirectoryTask,
        walker: &mut Peekable<ignore::Walk>,
        slice: &mut Slice,
    ) -> Result<bool, Halt> {
        loop {
            if self.index.indexing_cancelled() {
                return Err(Halt::Cancelled);
            }
            if self.walk_start.elapsed() >= self.budget.time_budget {
                self.coverage.time_limit = true;
                return Err(Halt::Limit);
            }
            if slice.processed_entries >= directory.batch_size.max(self.directory_batch_limit) {
                // An empty continuation would outrank children and waste their next turn.
                return Ok(walker.peek().is_none());
            }
            let Some(result) = walker.next() else {
                return Ok(true);
            };
            if let Some(entry) = self.countable_entry(directory, result, slice) {
                self.index_entry(directory, entry, slice)?;
            }
        }
    }

    fn countable_entry(
        &mut self,
        directory: &DirectoryTask,
        result: Result<ignore::DirEntry, ignore::Error>,
        slice: &mut Slice,
    ) -> Option<ignore::DirEntry> {
        let Ok(entry) = result else {
            self.coverage.unreadable = true;
            return None;
        };
        if entry.depth() == 0 {
            self.coverage.unreadable |= entry.error().is_some();
            return None;
        }
        slice.seen_entries += 1;
        if slice.seen_entries <= directory.skipped_entries {
            return None;
        }
        slice.processed_entries += 1;
        self.coverage.unreadable |= entry.error().is_some();
        Some(entry)
    }

    fn index_entry(
        &mut self,
        directory: &DirectoryTask,
        entry: ignore::DirEntry,
        slice: &mut Slice,
    ) -> Result<(), Halt> {
        let is_directory = entry.file_type().is_some_and(|kind| kind.is_dir());
        if self
            .exclusions
            .is_excluded(entry.path(), entry.file_name(), is_directory)
        {
            return Ok(());
        }
        // Structural entries are cheap within a branch so nested documents progress
        // before dense runs of regular files consume the shared entry budget.
        slice.work = slice.work.saturating_add(if is_directory { 1 } else { 8 });
        if directory.probe_only {
            self.coverage.depth_limit = true;
            return Ok(());
        }
        let path = entry.into_path();
        match admit_path(&mut self.indexed_paths, &path, self.budget.max_entries) {
            PathAdmission::Duplicate => return Ok(()),
            PathAdmission::EntryLimit => {
                self.coverage.entry_limit = true;
                return Err(Halt::Limit);
            }
            PathAdmission::Unique => {}
        }
        self.pending_items
            .push(SearchItem::new(path.clone(), &directory.root, is_directory));
        self.indexed_entries += 1;
        if is_directory {
            self.discover_child(path, slice);
        }
        self.publish_pending();
        Ok(())
    }

    fn discover_child(&mut self, path: PathBuf, slice: &mut Slice) {
        // Keep one queue slot available for this slice's continuation. A child that
        // cannot be admitted is omitted, while already queued work still completes.
        if self.pending_directory_count < self.budget.max_pending_directories.saturating_sub(1) {
            self.pending_directory_count += 1;
            slice.children.push(path);
        } else {
            self.coverage.directory_limit = true;
        }
    }

    fn publish_pending(&mut self) {
        if self.pending_items.len() >= 256 {
            append_index_items(self.index, &mut self.pending_items, true, self.coverage);
        }
        if self.last_publish.elapsed() >= PUBLISH_INTERVAL {
            append_index_items(self.index, &mut self.pending_items, true, self.coverage);
            self.index.broadcast_change();
            self.last_publish = Instant::now();
        }
    }

    fn finish(mut self) {
        append_index_items(self.index, &mut self.pending_items, false, self.coverage);
        let elapsed_ms = self.walk_start.elapsed().as_millis() as u64;
        if self.coverage.is_partial() {
            tracing::warn!(
                entries = self.indexed_entries,
                elapsed_ms,
                coverage = ?self.coverage,
                "search index partial"
            );
        } else {
            tracing::debug!(
                entries = self.indexed_entries,
                elapsed_ms,
                "search index built"
            );
        }
        self.index.broadcast_change();
    }
}

pub(super) fn build_index(index: &SharedIndex, spec: WalkSpec) {
    let mut walk = Walk::new(index, spec.show_hidden, spec.budget, spec.exclusions);
    walk.schedule_roots(spec.roots);
    if let Err(Halt::Cancelled) = walk.run() {
        return;
    }
    walk.finish();
}

pub(super) fn append_index_items(
    index: &SharedIndex,
    items: &mut Vec<SearchItem>,
    indexing: bool,
    coverage: SearchCoverage,
) {
    let mut state = index
        .state
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if index.cancel_initial_indexer.load(Ordering::Acquire) {
        items.clear();
        return;
    }
    state.items.append(items);
    state.indexing = indexing;
    state.coverage = coverage;
}

impl PartialEq for ScheduledDirectory {
    fn eq(&self, other: &Self) -> bool {
        self.task.virtual_work == other.task.virtual_work
            && self.task.depth == other.task.depth
            && self.sequence == other.sequence
    }
}

impl Eq for ScheduledDirectory {}

impl PartialOrd for ScheduledDirectory {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ScheduledDirectory {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other
            .task
            .virtual_work
            .cmp(&self.task.virtual_work)
            .then_with(|| other.task.depth.cmp(&self.task.depth))
            .then_with(|| other.sequence.cmp(&self.sequence))
    }
}
