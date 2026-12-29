// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    ops::Range,
    path::{Path, PathBuf},
};

use frizbee::{CaseMatching, Config, Matcher, Pattern};

use super::{fold_char, fold_for_search};

// Name matches must outrank path-only matches regardless of frecency.
const NAME_TERM_TIER: i64 = 1 << 32;
// About four matched characters: frecency should only reorder similar matches.
const MAX_FRECENCY_BIAS: f64 = 48.0;
const FRECENCY_BIAS_SCALE: f64 = 12.0;
const EXACT_NAME_BONUS: i64 = 4 * MAX_FRECENCY_BIAS as i64;
const EXACT_PATH_BONUS: i64 = NAME_TERM_TIER / 2;
const ANCESTOR_DECAY: f64 = 0.5;

#[derive(Clone, Debug)]
pub struct PathQuery {
    terms: Vec<Pattern>,
    exclusions: Vec<Pattern>,
}

impl PathQuery {
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let (exclusions, terms): (Vec<_>, Vec<_>) = Pattern::parse_query(&fold_for_search(text))
            .into_iter()
            .partition(|pattern| pattern.negated);
        Self {
            terms,
            exclusions: exclusions
                .into_iter()
                .map(|pattern| pattern.negated(false))
                .collect(),
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty() && self.exclusions.is_empty()
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SplitHighlights {
    pub name: Vec<(usize, usize)>,
    pub detail: Vec<(usize, usize)>,
}

#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub struct TextScore {
    name_terms: u32,
    quality: u32,
}

impl TextScore {
    #[must_use]
    pub const fn name_terms(self) -> u32 {
        self.name_terms
    }

    #[must_use]
    pub const fn quality(self) -> u32 {
        self.quality
    }
}

#[must_use]
pub fn rank(text: TextScore, frecency_bias: i64) -> i64 {
    i64::from(text.name_terms) * NAME_TERM_TIER + i64::from(text.quality) + frecency_bias
}

#[must_use]
pub fn exact_bonus(path: &str, name_start: usize, query: &str) -> i64 {
    if path == query {
        EXACT_PATH_BONUS
    } else if &path[name_start..] == query {
        EXACT_NAME_BONUS
    } else {
        0
    }
}

#[derive(Clone, Debug)]
pub struct PathMatcher {
    terms: Vec<Matcher>,
    exclusions: Vec<Matcher>,
}

impl PathMatcher {
    #[must_use]
    pub fn new(query: &PathQuery) -> Self {
        // Queries and haystacks are both folded, so case never needs ignoring.
        let config = Config::default().casing(CaseMatching::Respect);
        let compile = |patterns: &[Pattern]| {
            patterns
                .iter()
                .map(|pattern| Matcher::new(pattern.clone(), &config))
                .collect()
        };
        Self {
            terms: compile(&query.terms),
            exclusions: compile(&query.exclusions),
        }
    }

    #[must_use]
    pub fn score(&mut self, path: &str, name_start: usize) -> Option<TextScore> {
        if self.terms.is_empty() && self.exclusions.is_empty() {
            return None;
        }
        if self
            .exclusions
            .iter_mut()
            .any(|matcher| matcher.match_one(path, 0).is_some())
        {
            return None;
        }
        let name = &path[name_start..];
        let mut score = TextScore::default();
        for matcher in &mut self.terms {
            if let Some(found) = matcher.match_one(name, 0) {
                score.name_terms += 1;
                score.quality += u32::from(found.score);
            } else {
                score.quality += u32::from(matcher.match_one(path, 0)?.score);
            }
        }
        Some(score)
    }

    #[must_use]
    pub fn highlight(&mut self, path: &str, name_start: usize) -> Vec<Range<usize>> {
        let (folded, spans) = fold_with_spans(path);
        let folded_name_start = spans.partition_point(|span| span.start < name_start);
        let name = &folded[folded_name_start..];
        let mut matched = Vec::new();
        for matcher in &mut self.terms {
            if let Some(found) = matcher.match_one_indices(name, 0) {
                matched.extend(
                    found
                        .indices
                        .iter()
                        .map(|&index| folded_name_start + index as usize),
                );
            } else if let Some(found) = matcher.match_one_indices(&folded, 0) {
                matched.extend(found.indices.iter().map(|&index| index as usize));
            }
        }
        let mut ranges: Vec<Range<usize>> = matched
            .into_iter()
            .filter_map(|index| spans.get(index).cloned())
            .collect();
        ranges.sort_unstable_by_key(|range| range.start);
        merge_ranges(ranges)
    }

    #[must_use]
    pub fn highlight_split(&mut self, relative: &str, parent_display: &str) -> SplitHighlights {
        let name_start = relative
            .rfind(std::path::MAIN_SEPARATOR)
            .map_or(0, |pos| pos + std::path::MAIN_SEPARATOR.len_utf8());
        let ranges = self.highlight(relative, name_start);
        SplitHighlights {
            name: project_name_ranges(&ranges, name_start),
            detail: project_detail_ranges(&ranges, relative, name_start, parent_display),
        }
    }

    #[must_use]
    pub fn name_highlight(&mut self, root: &Path, path: &Path) -> Vec<Range<usize>> {
        let relative = path.strip_prefix(root).unwrap_or(path).to_string_lossy();
        let name_len = path
            .file_name()
            .map_or(0, |name| name.to_string_lossy().len());
        let name_start = relative.len().saturating_sub(name_len);
        self.highlight(&relative, name_start)
            .into_iter()
            .filter(|range| range.end > name_start)
            .map(|range| range.start.max(name_start) - name_start..range.end - name_start)
            .collect()
    }
}

fn merge_ranges(ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for range in ranges {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

fn project_name_ranges(ranges: &[Range<usize>], name_start: usize) -> Vec<(usize, usize)> {
    ranges
        .iter()
        .filter(|range| range.end > name_start)
        .map(|range| {
            (
                range.start.max(name_start) - name_start,
                range.end - name_start,
            )
        })
        .collect()
}

fn project_detail_ranges(
    ranges: &[Range<usize>],
    relative: &str,
    name_start: usize,
    parent_display: &str,
) -> Vec<(usize, usize)> {
    if name_start == 0 {
        return Vec::new();
    }
    let sep_len = std::path::MAIN_SEPARATOR.len_utf8();
    let parent_end = name_start.saturating_sub(sep_len);
    let rel_parent = &relative[..parent_end];
    if rel_parent.is_empty() {
        return Vec::new();
    }
    let offset = parent_display_offset(parent_display, rel_parent);
    let Some(offset) = offset else {
        return Vec::new();
    };
    ranges
        .iter()
        .filter(|range| range.start < parent_end)
        .map(|range| {
            let start = offset + range.start;
            let end = offset + range.end.min(parent_end);
            (start, end)
        })
        .collect()
}

fn parent_display_offset(parent_display: &str, rel_parent: &str) -> Option<usize> {
    if let Some(rest) = parent_display.strip_prefix("~/")
        && rest == rel_parent
    {
        return Some(2);
    }
    if parent_display.ends_with(rel_parent) {
        let start = parent_display.len() - rel_parent.len();
        if start == 0 || parent_display.as_bytes()[start - 1] == b'/' {
            return Some(start);
        }
    }
    None
}

// Unlike scoring, this preserves source spans without NFC composition.
fn fold_with_spans(text: &str) -> (String, Vec<Range<usize>>) {
    let mut folded = String::with_capacity(text.len());
    let mut spans: Vec<Range<usize>> = Vec::with_capacity(text.len());
    for (start, character) in text.char_indices() {
        let span = start..start + character.len_utf8();
        push_folded_char(&mut folded, &mut spans, character, span);
    }
    (folded, spans)
}

fn push_folded_char(
    folded: &mut String,
    spans: &mut Vec<Range<usize>>,
    character: char,
    span: Range<usize>,
) {
    for lower in fold_char(character) {
        if lower == '\u{307}' && folded.ends_with('i') {
            if let Some(dotted) = spans.last_mut() {
                dotted.end = span.end;
            }
            continue;
        }
        folded.push(lower);
        spans.extend(std::iter::repeat_n(span.clone(), lower.len_utf8()));
    }
}

fn is_valid_folder_entry(root: &Path, folder: &Path, frecency: f64) -> bool {
    frecency > 0.0 && frecency.is_finite() && folder != root && folder.starts_with(root)
}

fn folder_for_entry(path: PathBuf, is_dir: bool) -> Option<PathBuf> {
    if is_dir {
        Some(path)
    } else {
        path.parent().map(Path::to_path_buf)
    }
}

fn collect_history_folders(
    folders: &mut Vec<(PathBuf, f64)>,
    history: &crate::launcher::history::LauncherHistoryData,
    now_unix: u64,
) {
    for entry in history.entries() {
        let Some(path) = path_from_history_id(&entry.desktop_id) else {
            continue;
        };
        let score =
            crate::launcher::history::frecency_boost(entry.rank, entry.last_accessed, now_unix);
        if score > 0.0
            && let Some(folder) = folder_for_entry(path.clone(), path.is_dir())
        {
            folders.push((folder, score));
        }
    }
}

fn collect_recent_folders(
    folders: &mut Vec<(PathBuf, f64)>,
    recent_files: &[crate::launcher::model::RecentFile],
    now_unix: u64,
) {
    for file in recent_files {
        let last_accessed = u64::try_from(file.modified_unix.max(0)).unwrap_or(0);
        let score = crate::launcher::history::frecency_boost(1.0, last_accessed, now_unix);
        if score > 0.0
            && let Some(folder) = folder_for_entry(file.path.clone(), file.is_dir)
        {
            folders.push((folder, score));
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct Frecency {
    root_len: usize,
    folders: HashMap<PathBuf, f64>,
}

impl Frecency {
    // The root and its ancestors would bias every result equally.
    #[must_use]
    pub fn within(root: &Path, folders: impl IntoIterator<Item = (PathBuf, f64)>) -> Self {
        let mut merged: HashMap<PathBuf, f64> = HashMap::new();
        for (folder, frecency) in folders {
            if is_valid_folder_entry(root, &folder, frecency) {
                *merged.entry(folder).or_insert(0.0) += frecency;
            }
        }
        Self {
            root_len: root.as_os_str().len(),
            folders: merged,
        }
    }

    #[must_use]
    pub fn from_launcher(
        root: &Path,
        history: &crate::launcher::history::LauncherHistoryData,
        recent_files: &[crate::launcher::model::RecentFile],
        now_unix: u64,
    ) -> Self {
        let mut folders = Vec::new();
        collect_history_folders(&mut folders, history, now_unix);
        collect_recent_folders(&mut folders, recent_files, now_unix);
        Self::within(root, folders)
    }

    // Prefer the nearest visited ancestor, not the most frequently visited one.
    #[must_use]
    pub fn bias(&self, path: &Path, is_directory: bool) -> i64 {
        if self.folders.is_empty() {
            return 0;
        }
        let nearest = if is_directory {
            Some(path)
        } else {
            path.parent()
        };
        nearest
            .into_iter()
            .flat_map(Path::ancestors)
            .take_while(|folder| folder.as_os_str().len() > self.root_len)
            .enumerate()
            .find_map(|(distance, folder)| {
                self.folders
                    .get(folder)
                    .map(|frecency| frecency * ANCESTOR_DECAY.powi(distance as i32))
            })
            .map_or(0, |frecency| {
                (frecency.ln_1p() * FRECENCY_BIAS_SCALE).min(MAX_FRECENCY_BIAS) as i64
            })
    }
}

fn path_from_history_id(id: &str) -> Option<PathBuf> {
    let raw = id.strip_prefix("file.").unwrap_or(id);
    raw.starts_with('/').then(|| PathBuf::from(raw))
}

#[cfg(test)]
mod tests;
