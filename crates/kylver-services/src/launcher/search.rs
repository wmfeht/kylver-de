// SPDX-License-Identifier: MIT

//! Multi-tier fuzzy, prefix, word, and keyword ranked search across desktop applications, open
//! compositor windows, recent files, and Kylver system menu items, exposed both via legacy
//! helpers and pluggable [`SearchProvider`] implementations registered in [`ProviderRegistry`].

use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::Arc;

use crate::launcher::LauncherSnapshot;
use crate::launcher::calculator::CalculatorProvider;
use crate::launcher::command_runner::CommandRunnerProvider;
use crate::launcher::fzf::{FzfMatch, fzf_score};
use crate::launcher::history::LauncherHistoryStore;
use crate::launcher::model::{
    AppBadge, DisplayRow, LauncherActionKind, MenuItem, MenuKind, MenuTree, OpenWindowEntry,
    RecentFile, RowSection,
};
use crate::launcher::pins::PinStore;
use crate::launcher::provider::{ProviderRegistry, SearchContext, SearchProvider};

/// Stable [`SearchProvider::id`] for [`MenuTreeProvider`].
pub const MENU_TREE_PROVIDER_ID: &str = "kylver.menu-tree";
/// Built-in [`SearchProvider::priority`] for [`MenuTreeProvider`].
pub const MENU_TREE_PROVIDER_PRIORITY: u16 = 50;

/// Stable [`SearchProvider::id`] for [`OpenWindowProvider`].
pub const OPEN_WINDOW_PROVIDER_ID: &str = "kylver.open-windows";
/// Built-in [`SearchProvider::priority`] for [`OpenWindowProvider`].
pub const OPEN_WINDOW_PROVIDER_PRIORITY: u16 = 60;

/// Stable [`SearchProvider::id`] for [`RecentFileProvider`].
pub const RECENT_FILE_PROVIDER_ID: &str = "kylver.recent-files";
/// Built-in [`SearchProvider::priority`] for [`RecentFileProvider`].
pub const RECENT_FILE_PROVIDER_PRIORITY: u16 = 70;

/// Built-in [`SearchProvider`] searching installed desktop applications and system menu items
/// inside [`LauncherSnapshot::menu_tree`].
#[derive(Clone, Copy, Debug, Default)]
pub struct MenuTreeProvider;

impl MenuTreeProvider {
    /// Creates a new [`MenuTreeProvider`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl SearchProvider for MenuTreeProvider {
    fn id(&self) -> &str {
        MENU_TREE_PROVIDER_ID
    }

    fn priority(&self) -> u16 {
        MENU_TREE_PROVIDER_PRIORITY
    }

    fn is_built_in(&self) -> bool {
        true
    }

    fn handles_query(&self, ctx: &SearchContext<'_>) -> bool {
        if ctx.trimmed_query.is_empty() {
            return false;
        }
        let active = resolve_active_menu(&ctx.snapshot.menu_tree, ctx.active_menu);
        active != "windows" && active != "recent"
    }

    fn query(&self, ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
        if ctx.trimmed_query.is_empty() {
            return Vec::new();
        }
        let active = resolve_active_menu(&ctx.snapshot.menu_tree, ctx.active_menu);
        search_menu_tree_rows(&MenuTreeSearch {
            tree: &ctx.snapshot.menu_tree,
            pins: &ctx.snapshot.pins,
            history: &ctx.snapshot.launcher_history,
            active,
            trimmed_query: ctx.trimmed_query,
            now_unix: ctx.now_unix,
        })
    }
}

/// Built-in [`SearchProvider`] searching open compositor windows inside
/// [`LauncherSnapshot::open_windows`].
#[derive(Clone, Copy, Debug, Default)]
pub struct OpenWindowProvider;

impl OpenWindowProvider {
    /// Creates a new [`OpenWindowProvider`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl SearchProvider for OpenWindowProvider {
    fn id(&self) -> &str {
        OPEN_WINDOW_PROVIDER_ID
    }

    fn priority(&self) -> u16 {
        OPEN_WINDOW_PROVIDER_PRIORITY
    }

    fn is_built_in(&self) -> bool {
        true
    }

    fn predicates(&self) -> Vec<kylver_luau::NormalizedPredicate> {
        kylver_luau::NormalizedPredicate::prefix("@")
            .into_iter()
            .collect()
    }

    fn handles_query(&self, ctx: &SearchContext<'_>) -> bool {
        if ctx.trimmed_query.is_empty() || !ctx.show_open_windows {
            return false;
        }
        if ctx.trimmed_query.starts_with('@') {
            return true;
        }
        let active = resolve_active_menu(&ctx.snapshot.menu_tree, ctx.active_menu);
        active == "root" || active == "windows"
    }

    fn is_exclusive(&self, ctx: &SearchContext<'_>) -> bool {
        ctx.show_open_windows && ctx.trimmed_query.starts_with('@')
    }

    fn query(&self, ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
        if ctx.trimmed_query.is_empty() || !ctx.show_open_windows {
            return Vec::new();
        }
        if let Some(rest) = ctx.trimmed_query.strip_prefix('@') {
            let trimmed = rest.trim();
            if trimmed.is_empty() {
                let duplicates = window_duplicate_counts(&ctx.snapshot.open_windows);
                return ctx
                    .snapshot
                    .open_windows
                    .iter()
                    .enumerate()
                    .map(|(idx, win)| {
                        let disambiguate = is_duplicate_window(win, &duplicates);
                        window_to_row(win, i64::try_from(idx).unwrap_or(0), disambiguate)
                    })
                    .collect();
            }
            return search_open_window_rows(
                &ctx.snapshot.open_windows,
                "windows",
                trimmed,
                ctx.show_open_windows,
            );
        }
        let active = resolve_active_menu(&ctx.snapshot.menu_tree, ctx.active_menu);
        search_open_window_rows(
            &ctx.snapshot.open_windows,
            active,
            ctx.trimmed_query,
            ctx.show_open_windows,
        )
    }
}

/// Built-in [`SearchProvider`] searching recently opened local files inside
/// [`LauncherSnapshot::recent_files`].
#[derive(Clone, Copy, Debug, Default)]
pub struct RecentFileProvider;

impl RecentFileProvider {
    /// Creates a new [`RecentFileProvider`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl SearchProvider for RecentFileProvider {
    fn id(&self) -> &str {
        RECENT_FILE_PROVIDER_ID
    }

    fn priority(&self) -> u16 {
        RECENT_FILE_PROVIDER_PRIORITY
    }

    fn is_built_in(&self) -> bool {
        true
    }

    fn predicates(&self) -> Vec<kylver_luau::NormalizedPredicate> {
        kylver_luau::NormalizedPredicate::prefix("/")
            .into_iter()
            .collect()
    }

    fn handles_query(&self, ctx: &SearchContext<'_>) -> bool {
        if ctx.trimmed_query.is_empty() {
            return false;
        }
        if ctx.trimmed_query.starts_with('/') {
            return true;
        }
        let active = resolve_active_menu(&ctx.snapshot.menu_tree, ctx.active_menu);
        active == "root" || active == "recent"
    }

    fn is_exclusive(&self, ctx: &SearchContext<'_>) -> bool {
        ctx.trimmed_query.starts_with('/')
    }

    fn query(&self, ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
        if ctx.trimmed_query.is_empty() {
            return Vec::new();
        }
        if let Some(rest) = ctx.trimmed_query.strip_prefix('/') {
            let trimmed = rest.trim();
            let indexed = ctx
                .snapshot
                .file_index
                .search_rows(RECENT_FILE_PROVIDER_ID, trimmed, 32);
            if !indexed.is_empty() {
                return indexed;
            }
            if trimmed.is_empty() {
                return ctx
                    .snapshot
                    .recent_files
                    .iter()
                    .enumerate()
                    .map(|(idx, file)| recent_to_row(file, i64::try_from(idx).unwrap_or(0)))
                    .collect();
            }
            return search_recent_file_rows(&ctx.snapshot.recent_files, "recent", trimmed);
        }
        let active = resolve_active_menu(&ctx.snapshot.menu_tree, ctx.active_menu);
        search_recent_file_rows(&ctx.snapshot.recent_files, active, ctx.trimmed_query)
    }
}

impl ProviderRegistry {
    /// Builds a [`ProviderRegistry`] pre-registered with Kylver's five built-in launcher search
    /// providers: [`CalculatorProvider`], snapshot-backed [`CommandRunnerProvider`],
    /// [`MenuTreeProvider`], [`OpenWindowProvider`], and [`RecentFileProvider`].
    #[must_use]
    pub fn default_built_in() -> Self {
        let mut registry = Self::new();
        registry.register_default(Arc::new(CalculatorProvider::new()));
        registry.register_default(Arc::new(CommandRunnerProvider::from_snapshot()));
        registry.register_default(Arc::new(MenuTreeProvider::new()));
        registry.register_default(Arc::new(OpenWindowProvider::new()));
        registry.register_default(Arc::new(RecentFileProvider::new()));
        registry
    }
}

/// Convenience constructor returning [`ProviderRegistry::default_built_in`].
#[must_use]
pub fn built_in_registry() -> ProviderRegistry {
    ProviderRegistry::default_built_in()
}

/// Normalizes a dotted/slugged identifier into space-separated search tokens.
#[must_use]
pub fn searchable_token(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut prev_space = false;
    for ch in value.chars() {
        if matches!(ch, '.' | '_' | '-' | '/') {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = ch.is_whitespace();
        }
    }
    out
}

/// Returns the final `.`-separated segment of a launcher item ID.
#[must_use]
pub fn leaf_id_for(id: &str) -> &str {
    id.rsplit('.').next().unwrap_or(id)
}

/// Builds the lowercase search haystack for a [`MenuItem`] (label, leaf ID, aliases, search terms).
#[must_use]
pub fn name_search_text(entry: &MenuItem) -> String {
    let mut parts = Vec::with_capacity(3 + entry.aliases.len() + entry.search_terms.len());
    parts.push(entry.label.clone());
    parts.push(searchable_token(leaf_id_for(&entry.id)));
    if !entry.app_id.is_empty() {
        parts.push(searchable_token(&entry.app_id));
    }
    for alias in entry.aliases.iter().chain(entry.search_terms.iter()) {
        parts.push(searchable_token(alias));
    }
    parts.join(" ").to_lowercase()
}

/// Computes a fuzzy subsequence penalty score when every non-whitespace character in `needle`
/// appears in order within `haystack`. Returns `None` if `needle` is not a subsequence.
///
/// Lower scores indicate tighter, earlier, and more word-boundary-aligned matches.
#[must_use]
pub fn fuzzy_subsequence_score(needle: &str, haystack: &str) -> Option<i64> {
    let needle_chars: Vec<char> = needle.chars().filter(|c| !c.is_whitespace()).collect();
    if needle_chars.len() < 2 {
        return None;
    }
    let hay_chars: Vec<char> = haystack.chars().collect();
    let mut ni = 0usize;
    let mut first_pos = None;
    let mut prev_pos = None;
    let mut gaps: i64 = 0;
    let mut boundary_hits: i64 = 0;

    for (hi, &ch) in hay_chars.iter().enumerate() {
        if ni < needle_chars.len() && ch == needle_chars[ni] {
            first_pos.get_or_insert(hi);
            if let Some(prev) = prev_pos {
                let step = hi.saturating_sub(prev + 1);
                gaps = gaps.saturating_add(i64::try_from(step).unwrap_or(64));
            }
            boundary_hits += i64::from(is_word_boundary(&hay_chars, hi));
            prev_pos = Some(hi);
            ni += 1;
        }
    }

    if ni != needle_chars.len() {
        return None;
    }

    let start_penalty = i64::try_from(first_pos.unwrap_or(0)).unwrap_or(32).min(20);
    let gap_penalty = gaps.min(40);
    let boundary_bonus = boundary_hits.min(6) * 2;
    Some((75 + start_penalty + gap_penalty - boundary_bonus).max(58))
}

fn is_word_boundary(chars: &[char], index: usize) -> bool {
    index == 0 || chars.get(index - 1).is_some_and(|c| !c.is_alphanumeric())
}

const MIN_DESCRIPTION_PREFIX_LEN: usize = 3;

fn search_words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
}

fn term_in_search_words(term: &str, text: &str) -> bool {
    search_words(text).any(|word| word == term)
}

fn term_matches_description(term: &str, text: &str) -> bool {
    term_in_search_words(term, text)
        || (term.chars().count() >= MIN_DESCRIPTION_PREFIX_LEN
            && search_words(text).any(|word| word.starts_with(term)))
}

fn is_direct_settings_destination(entry: &MenuItem) -> bool {
    entry.parent == "settings"
}

fn short_query_matches_words(entry: &MenuItem, term: &str) -> bool {
    search_words(&entry.label.to_lowercase()).any(|word| word.starts_with(term))
        || entry
            .aliases
            .iter()
            .flat_map(|alias| alias.split(|c: char| !c.is_alphanumeric()))
            .filter(|word| !word.is_empty())
            .any(|word| word.to_lowercase().starts_with(term))
}

fn all_search_terms_match(query: &str, mut predicate: impl FnMut(&str) -> bool) -> bool {
    let mut saw_term = false;
    let all_match = search_words(query).all(|term| {
        saw_term = true;
        predicate(term)
    });
    saw_term && all_match
}

/// Checks whether a [`MenuItem`] matches `query` (exact, prefix, word, keyword, description, or
/// fuzzy subsequence).
#[must_use]
pub fn matches_query(entry: &MenuItem, query: &str) -> bool {
    if entry.id == "root" {
        return false;
    }
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return true;
    }
    let needle = trimmed.to_lowercase();
    if is_direct_settings_destination(entry)
        && all_search_terms_match(&needle, |term| {
            term.chars().count() < MIN_DESCRIPTION_PREFIX_LEN
        })
    {
        return all_search_terms_match(&needle, |term| short_query_matches_words(entry, term));
    }

    let name_text = name_search_text(entry);
    let description_text = entry.description.to_lowercase();
    if all_search_terms_match(&needle, |term| {
        name_text.contains(term) || term_matches_description(term, &description_text)
    }) {
        return true;
    }

    fuzzy_subsequence_score(&needle, &entry.label.to_lowercase()).is_some()
}

const TIER_EXACT: i64 = -90_000;
const TIER_NAME: i64 = -50_000;
const TIER_SECONDARY: i64 = -10_000;
const TIER_SPAN: f64 = 29_990.0;
const MAX_COMBINED_SCORE: f64 = 2_999.0;
const SCORE_SCALE: f64 = 10.0;

#[must_use]
fn combined_rank_score(tier_base: i64, fzf: i32, frecency: f64) -> i64 {
    let combined = (f64::from(fzf.max(0)) + frecency.max(0.0)).clamp(0.0, MAX_COMBINED_SCORE);
    tier_base + (TIER_SPAN - combined * SCORE_SCALE).round() as i64
}

#[must_use]
pub fn search_score(_tree: &MenuTree, entry: &MenuItem, query: &str, _pinned: bool) -> i64 {
    let trimmed = query.trim();
    let query_norm = normalize_phrase(trimmed);
    rank_menu_entry(entry, trimmed, &query_norm).map_or(i64::MAX, |hit| {
        combined_rank_score(hit.tier_base, hit.fzf_score, 0.0)
    })
}

struct MenuMatchHit {
    tier_base: i64,
    fzf_score: i32,
    match_ranges: Vec<(usize, usize)>,
    detail_override: Option<(String, Vec<(usize, usize)>)>,
    matched_alias: bool,
}

fn is_short_settings_blocked(entry: &MenuItem, needle: &str) -> bool {
    is_direct_settings_destination(entry)
        && all_search_terms_match(needle, |term| {
            term.chars().count() < MIN_DESCRIPTION_PREFIX_LEN
        })
        && !all_search_terms_match(needle, |term| short_query_matches_words(entry, term))
}

fn fzf_match_either(
    trimmed: &str,
    query_norm: &str,
    haystack: &str,
) -> Option<crate::launcher::fzf::FzfMatch> {
    fzf_score(trimmed, haystack).or_else(|| fzf_score(query_norm, haystack))
}

fn rank_menu_entry(entry: &MenuItem, trimmed: &str, query_norm: &str) -> Option<MenuMatchHit> {
    if entry.id == "root" || query_norm.is_empty() {
        return None;
    }
    let needle = trimmed.to_lowercase();
    if is_short_settings_blocked(entry, &needle) {
        return None;
    }
    let is_exact =
        entry.label.to_lowercase() == needle || normalize_phrase(&entry.label) == query_norm;
    if let Some(m) = fzf_match_either(trimmed, query_norm, &entry.label) {
        return Some(MenuMatchHit {
            tier_base: if is_exact { TIER_EXACT } else { TIER_NAME },
            fzf_score: m.score,
            match_ranges: m.byte_ranges(&entry.label),
            detail_override: None,
            matched_alias: false,
        });
    }
    if is_exact {
        return Some(MenuMatchHit {
            tier_base: TIER_EXACT,
            fzf_score: 0,
            match_ranges: vec![(0, entry.label.len())],
            detail_override: None,
            matched_alias: false,
        });
    }
    rank_secondary_fields(entry, trimmed, query_norm)
}

type SecondaryHit = (i32, Option<(String, Vec<(usize, usize)>)>, bool);

fn score_description(entry: &MenuItem, trimmed: &str, query_norm: &str) -> Option<SecondaryHit> {
    if entry.description.is_empty() {
        return None;
    }
    let desc_lower = entry.description.to_lowercase();
    let q_lower = query_norm.to_lowercase();
    if !all_search_terms_match(&q_lower, |term| term_matches_description(term, &desc_lower)) {
        return None;
    }
    let m = fzf_match_either(trimmed, query_norm, &entry.description)?;
    let ranges = m.byte_ranges(&entry.description);
    Some((m.score, Some((entry.description.clone(), ranges)), false))
}

fn score_alias(
    alias: &str,
    label_norm: &str,
    trimmed: &str,
    query_norm: &str,
) -> Option<SecondaryHit> {
    if alias.trim().is_empty() || normalize_phrase(alias) == label_norm {
        return None;
    }
    let m = fzf_match_either(trimmed, query_norm, alias)?;
    let ranges = m.byte_ranges(alias);
    Some((m.score, Some((alias.to_owned(), ranges)), true))
}

fn score_token(token: &str, trimmed: &str, query_norm: &str) -> Option<SecondaryHit> {
    let hay = searchable_token(token);
    let m = fzf_match_either(trimmed, query_norm, &hay)?;
    let ranges = m.byte_ranges(&hay);
    Some((m.score, Some((hay, ranges)), true))
}

fn score_original_label(entry: &MenuItem, trimmed: &str, query_norm: &str) -> Option<SecondaryHit> {
    if entry.kind != MenuKind::App {
        return None;
    }
    if entry.original_label.is_empty() || entry.original_label == entry.label {
        return None;
    }
    let m = fzf_match_either(trimmed, query_norm, &entry.original_label)?;
    let ranges = m.byte_ranges(&entry.original_label);
    Some((m.score, Some((entry.original_label.clone(), ranges)), true))
}

fn rank_secondary_fields(
    entry: &MenuItem,
    trimmed: &str,
    query_norm: &str,
) -> Option<MenuMatchHit> {
    let label_norm = normalize_phrase(&entry.label);
    let desc_hit = score_description(entry, trimmed, query_norm);
    let alias_hit = entry
        .aliases
        .iter()
        .filter_map(|alias| score_alias(alias, &label_norm, trimmed, query_norm))
        .max_by_key(|hit| hit.0);
    let token_hit = std::iter::once(leaf_id_for(&entry.id))
        .chain((!entry.app_id.is_empty()).then_some(entry.app_id.as_str()))
        .chain(entry.search_terms.iter().map(String::as_str))
        .filter_map(|token| score_token(token, trimmed, query_norm))
        .max_by_key(|hit| hit.0);
    let orig_hit = score_original_label(entry, trimmed, query_norm);
    let (score, detail_override, matched_alias) = [token_hit, alias_hit, desc_hit, orig_hit]
        .into_iter()
        .flatten()
        .max_by_key(|hit| hit.0)?;
    Some(MenuMatchHit {
        tier_base: TIER_SECONDARY,
        fzf_score: score,
        match_ranges: Vec::new(),
        detail_override,
        matched_alias,
    })
}

fn search_row_detail(tree: &MenuTree, entry: &MenuItem) -> String {
    let parent_path = tree.parent_path_for(&entry.id);
    if entry.kind == MenuKind::App {
        return if !entry.description.is_empty() {
            entry.description.clone()
        } else {
            parent_path
        };
    }
    if parent_path.is_empty() {
        return entry.description.clone();
    }
    if entry.parent == "settings" && !entry.description.is_empty() {
        format!("{parent_path} · {}", entry.description)
    } else {
        parent_path
    }
}

fn format_hit_detail(
    tree: &MenuTree,
    entry: &MenuItem,
    hit: &MenuMatchHit,
) -> (String, Vec<(usize, usize)>) {
    let Some((matched_text, ranges)) = hit.detail_override.as_ref() else {
        return (search_row_detail(tree, entry), Vec::new());
    };
    if !hit.matched_alias {
        let detail = search_row_detail(tree, entry);
        if let Some(offset) = detail.find(matched_text.as_str()) {
            let shifted = ranges
                .iter()
                .map(|&(s, e)| (offset + s, offset + e))
                .collect();
            return (detail, shifted);
        }
        return (matched_text.clone(), ranges.clone());
    }
    let parent_path = tree.parent_path_for(&entry.id);
    let prefix = if !parent_path.is_empty() {
        format!("{parent_path} · Matches \"")
    } else {
        "Matches \"".to_owned()
    };
    let offset = prefix.len();
    let shifted = ranges
        .iter()
        .map(|&(s, e)| (offset + s, offset + e))
        .collect();
    let detail = if !parent_path.is_empty() {
        format!("{prefix}{matched_text}\"")
    } else if !entry.description.is_empty() {
        format!("{prefix}{matched_text}\" · {}", entry.description)
    } else {
        format!("{prefix}{matched_text}\"")
    };
    (detail, shifted)
}

pub(crate) fn normalize_phrase_public(value: &str) -> String {
    normalize_phrase(value)
}

fn normalize_phrase(value: &str) -> String {
    search_words(value)
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

fn should_skip_redundant_settings(
    entry: &MenuItem,
    tier_base: i64,
    has_settings_child_match: bool,
) -> bool {
    entry.id == "settings" && has_settings_child_match && tier_base > TIER_NAME
}

type TextMatchScore = (i64, Vec<(usize, usize)>, Vec<(usize, usize)>);

fn score_text_fzf(trimmed: &str, label: &str, extra: &str) -> Option<TextMatchScore> {
    let needle = trimmed.to_lowercase();
    let label_lower = label.to_lowercase();
    let is_exact = label_lower == needle;
    if let Some(m) = fzf_score(trimmed, label) {
        let tier = if is_exact { TIER_EXACT } else { TIER_NAME };
        let score = combined_rank_score(tier, m.score, 0.0);
        return Some((score, m.byte_ranges(label), Vec::new()));
    }
    let m: FzfMatch = fzf_score(trimmed, extra)?;
    let score = combined_rank_score(TIER_SECONDARY, m.score, 0.0);
    Some((score, Vec::new(), m.byte_ranges(extra)))
}

fn resolve_active_menu<'a>(tree: &MenuTree, active_menu: &'a str) -> &'a str {
    match active_menu {
        "windows" | "recent" => active_menu,
        "power" if tree.get("session").is_some() => "session",
        other if tree.get(other).is_some() => other,
        _ => "root",
    }
}

#[derive(Clone, Copy, Debug)]
pub struct DisplayRowRequest<'a> {
    pub tree: &'a MenuTree,
    pub pins: &'a PinStore,
    pub open_windows: &'a [OpenWindowEntry],
    pub recent_files: &'a [RecentFile],
    pub active_menu: &'a str,
    pub query: &'a str,
    pub show_open_windows: bool,
}

#[must_use]
pub fn build_display_rows(req: &DisplayRowRequest<'_>) -> Vec<DisplayRow> {
    let active = resolve_active_menu(req.tree, req.active_menu);
    let trimmed = req.query.trim();

    if !trimmed.is_empty() {
        let empty_history = LauncherHistoryStore::in_memory();
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let mut results = search_menu_tree_rows(&MenuTreeSearch {
            tree: req.tree,
            pins: req.pins,
            history: &empty_history,
            active,
            trimmed_query: trimmed,
            now_unix,
        });
        results.extend(search_open_window_rows(
            req.open_windows,
            active,
            trimmed,
            req.show_open_windows,
        ));
        results.extend(search_recent_file_rows(req.recent_files, active, trimmed));
        results.sort_by(|a, b| {
            a.score
                .cmp(&b.score)
                .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
                .then_with(|| a.item_id.cmp(&b.item_id))
        });
        return results;
    }

    if active == "windows" {
        if !req.show_open_windows {
            return Vec::new();
        }
        let duplicates = window_duplicate_counts(req.open_windows);
        return req
            .open_windows
            .iter()
            .enumerate()
            .map(|(idx, win)| {
                let disambiguate = is_duplicate_window(win, &duplicates);
                window_to_row(win, i64::try_from(idx).unwrap_or(0), disambiguate)
            })
            .collect();
    }

    if active == "recent" {
        return req
            .recent_files
            .iter()
            .enumerate()
            .map(|(idx, file)| recent_to_row(file, i64::try_from(idx).unwrap_or(0)))
            .collect();
    }

    browse_menu_rows(req.tree, req.pins, active)
}

fn pinned_rows(tree: &MenuTree, pins: &PinStore) -> Vec<DisplayRow> {
    let mut rows = Vec::new();
    for pin_id in pins.ids() {
        let Some(entry) = tree.get(&pin_id) else {
            continue;
        };
        let parent = tree.parent_path_for(&entry.id);
        let detail = if parent.is_empty() {
            entry.description.clone()
        } else {
            parent
        };
        let placement = RowPlacement {
            score: 0,
            section: RowSection::Pinned,
            pinned: true,
        };
        rows.push(make_display_row(tree, entry, detail, placement));
    }
    rows
}

fn browse_menu_rows(tree: &MenuTree, pins: &PinStore, active: &str) -> Vec<DisplayRow> {
    let mut rows = if active == "root" {
        pinned_rows(tree, pins)
    } else {
        Vec::new()
    };
    let mut main_rows = Vec::new();
    for id in &tree.order {
        let Some(child) = tree.get(id) else {
            continue;
        };
        if child.parent != active {
            continue;
        }
        let pinned = pins.is_pinned(&child.id);
        let order = i64::try_from(child.order).unwrap_or(0);
        let section = if active == "apps" {
            RowSection::Apps
        } else {
            RowSection::Main
        };
        main_rows.push(make_display_row(
            tree,
            child,
            child.description.clone(),
            RowPlacement {
                score: order,
                section,
                pinned,
            },
        ));
    }

    if active == "apps" {
        main_rows.sort_by(
            |a, b| match a.label.to_lowercase().cmp(&b.label.to_lowercase()) {
                Ordering::Equal => a.item_id.cmp(&b.item_id),
                other => other,
            },
        );
        disambiguate_duplicate_app_labels(&mut main_rows);
    }

    rows.extend(main_rows);
    rows
}

/// Convenience entry point searching an entire [`LauncherSnapshot`].
#[must_use]
pub fn search_launcher(
    snapshot: &LauncherSnapshot,
    active_menu: &str,
    query: &str,
    show_open_windows: bool,
) -> Vec<DisplayRow> {
    build_display_rows(&DisplayRowRequest {
        tree: &snapshot.menu_tree,
        pins: &snapshot.pins,
        open_windows: &snapshot.open_windows,
        recent_files: &snapshot.recent_files,
        active_menu,
        query,
        show_open_windows,
    })
}

struct MenuTreeSearch<'a> {
    tree: &'a MenuTree,
    pins: &'a PinStore,
    history: &'a LauncherHistoryStore,
    active: &'a str,
    trimmed_query: &'a str,
    now_unix: u64,
}

fn search_menu_tree_rows(params: &MenuTreeSearch<'_>) -> Vec<DisplayRow> {
    if matches!(params.active, "windows" | "recent") {
        return Vec::new();
    }
    let query_norm = normalize_phrase(params.trimmed_query);
    if query_norm.is_empty() {
        return Vec::new();
    }
    let matched: Vec<(&MenuItem, MenuMatchHit)> = params
        .tree
        .order
        .iter()
        .filter_map(|id| params.tree.get(id))
        .filter(|entry| {
            entry.id != "root" && params.tree.is_descendant_of(&entry.id, params.active)
        })
        .filter_map(|entry| {
            rank_menu_entry(entry, params.trimmed_query, &query_norm).map(|hit| (entry, hit))
        })
        .collect();
    let has_settings_child_match = matched.iter().any(|(entry, _)| entry.parent == "settings");

    let mut results = Vec::with_capacity(matched.len());
    for (entry, hit) in matched {
        if should_skip_redundant_settings(entry, hit.tier_base, has_settings_child_match) {
            continue;
        }
        let pinned = params.pins.is_pinned(&entry.id);
        let frecency = if entry.kind == MenuKind::App {
            params.history.boost_for(&entry.app_id, params.now_unix)
        } else {
            0.0
        };
        let last_launched = if entry.kind == MenuKind::App {
            params.history.last_accessed(&entry.app_id)
        } else {
            None
        };
        let (detail, detail_match_ranges) = format_hit_detail(params.tree, entry, &hit);
        let score = combined_rank_score(hit.tier_base, hit.fzf_score, frecency);
        let mut row = make_display_row(
            params.tree,
            entry,
            detail,
            RowPlacement {
                score,
                section: search_section(entry, params.active),
                pinned,
            },
        );
        row.match_ranges = hit.match_ranges;
        row.detail_match_ranges = detail_match_ranges;
        row.last_launched = last_launched;
        results.push(row);
    }
    disambiguate_duplicate_app_labels(&mut results);
    results
}

fn disambiguate_duplicate_app_labels(rows: &mut [DisplayRow]) {
    let mut label_counts: HashMap<String, usize> = HashMap::new();
    let mut label_orig_counts: HashMap<(String, String), usize> = HashMap::new();
    for row in rows.iter().filter(|row| row.kind == MenuKind::App) {
        let label_key = row.label.to_lowercase();
        let orig_key = row.original_label.to_lowercase();
        *label_counts.entry(label_key.clone()).or_insert(0) += 1;
        *label_orig_counts.entry((label_key, orig_key)).or_insert(0) += 1;
    }
    for row in rows.iter_mut().filter(|row| row.kind == MenuKind::App) {
        let label_key = row.label.to_lowercase();
        if label_counts.get(&label_key).copied().unwrap_or(0) > 1 {
            let orig_key = row.original_label.to_lowercase();
            let orig_collides = label_orig_counts
                .get(&(label_key, orig_key))
                .copied()
                .unwrap_or(0)
                > 1;
            append_disambiguation_marker(row, orig_collides);
        }
    }
}

fn append_disambiguation_marker(row: &mut DisplayRow, orig_collides: bool) {
    let use_original =
        !orig_collides && !row.original_label.is_empty() && row.original_label != row.label;
    let marker = if use_original {
        row.original_label.as_str()
    } else {
        row.app_id.as_str()
    };
    if marker.is_empty() || row.detail.split(" · ").any(|seg| seg.trim() == marker) {
        return;
    }
    if row.detail.is_empty() {
        row.detail = marker.to_owned();
    } else {
        row.detail = format!("{} · {marker}", row.detail);
    }
}

fn search_section(entry: &MenuItem, active: &str) -> RowSection {
    if entry.kind == MenuKind::App {
        RowSection::Apps
    } else if entry.parent == active {
        RowSection::Main
    } else {
        RowSection::Drilldown
    }
}

struct DetailSlice<'a> {
    detail: &'a str,
    sub: &'a str,
    ranges: &'a [(usize, usize)],
}

fn shift_ranges_in_detail(slice: &DetailSlice<'_>) -> Option<Vec<(usize, usize)>> {
    if slice.ranges.is_empty() {
        return None;
    }
    let offset = slice.detail.find(slice.sub)?;
    let in_bounds = slice
        .ranges
        .iter()
        .all(|&(_, e)| offset + e <= slice.detail.len());
    if !in_bounds {
        return None;
    }
    Some(
        slice
            .ranges
            .iter()
            .map(|&(s, e)| (offset + s, offset + e))
            .collect(),
    )
}

fn search_open_window_rows(
    open_windows: &[OpenWindowEntry],
    active: &str,
    trimmed_query: &str,
    show_open_windows: bool,
) -> Vec<DisplayRow> {
    if !show_open_windows || !matches!(active, "root" | "windows") {
        return Vec::new();
    }
    let duplicates = window_duplicate_counts(open_windows);
    let mut results = Vec::new();
    for win in open_windows {
        let label = win.display_label();
        let extra = format!(
            "{} {} workspace {}",
            searchable_token(&win.app_id),
            win.app_id,
            win.workspace_id
        );
        if let Some((score, match_ranges, detail_ranges)) =
            score_text_fzf(trimmed_query, &label, &extra)
        {
            let disambiguate = is_duplicate_window(win, &duplicates);
            let mut row = window_to_row(win, score, disambiguate);
            if match_ranges.is_empty() {
                row.detail_match_ranges = shift_ranges_in_detail(&DetailSlice {
                    detail: &row.detail,
                    sub: &extra,
                    ranges: &detail_ranges,
                })
                .or_else(|| {
                    fzf_score(trimmed_query, &row.detail).map(|m| m.byte_ranges(&row.detail))
                })
                .unwrap_or_default();
            }
            row.match_ranges = match_ranges;
            results.push(row);
        }
    }
    results
}

fn window_duplicate_counts(
    open_windows: &[OpenWindowEntry],
) -> HashMap<(String, String, u32), usize> {
    let mut counts = HashMap::new();
    for win in open_windows {
        *counts.entry(win.identity_key()).or_insert(0) += 1;
    }
    counts
}

fn is_duplicate_window(
    win: &OpenWindowEntry,
    counts: &HashMap<(String, String, u32), usize>,
) -> bool {
    counts.get(&win.identity_key()).copied().unwrap_or(0) > 1
}

fn search_recent_file_rows(
    recent_files: &[RecentFile],
    active: &str,
    trimmed_query: &str,
) -> Vec<DisplayRow> {
    if active != "root" && active != "recent" {
        return Vec::new();
    }
    let mut results = Vec::new();
    for file in recent_files {
        let extra = &file.parent_display;
        if let Some((score, match_ranges, detail_ranges)) =
            score_text_fzf(trimmed_query, &file.name, extra)
        {
            let mut row = recent_to_row(file, score);
            if match_ranges.is_empty() {
                row.detail_match_ranges = shift_ranges_in_detail(&DetailSlice {
                    detail: &row.detail,
                    sub: extra,
                    ranges: &detail_ranges,
                })
                .or_else(|| {
                    fzf_score(trimmed_query, &row.detail).map(|m| m.byte_ranges(&row.detail))
                })
                .unwrap_or_default();
            }
            row.match_ranges = match_ranges;
            results.push(row);
        }
    }
    results
}

struct RowPlacement {
    score: i64,
    section: RowSection,
    pinned: bool,
}

fn make_display_row(
    tree: &MenuTree,
    entry: &MenuItem,
    detail: String,
    placement: RowPlacement,
) -> DisplayRow {
    let target = entry.open_target().to_owned();
    let child_count = if entry.is_container() {
        tree.child_count(&target)
    } else {
        0
    };
    DisplayRow {
        provider_id: MENU_TREE_PROVIDER_ID.to_owned(),
        item_id: entry.id.clone(),
        kind: entry.kind,
        badge: entry.badge,
        icon: entry.icon.clone(),
        app_icon: entry.app_icon.clone(),
        icon_path: entry.icon_path.clone(),
        app_id: entry.app_id.clone(),
        label: entry.label.clone(),
        original_label: entry.original_label.clone(),
        icon_override: entry.icon_override.clone(),
        color_override: entry.color_override.clone(),
        target,
        detail,
        path: tree.path_for(&entry.id),
        child_count,
        action_kind: entry.action_kind.clone(),
        pinned: placement.pinned,
        score: placement.score,
        section: placement.section,
        match_ranges: Vec::new(),
        detail_match_ranges: Vec::new(),
        last_launched: None,
    }
}

fn window_to_row(win: &OpenWindowEntry, score: i64, disambiguate: bool) -> DisplayRow {
    let label = win.display_label();
    DisplayRow {
        provider_id: OPEN_WINDOW_PROVIDER_ID.to_owned(),
        item_id: win.item_id(),
        kind: MenuKind::Window,
        badge: AppBadge::None,
        icon: "app-window".to_owned(),
        app_icon: win.app_id.clone(),
        icon_path: None,
        app_id: win.app_id.clone(),
        label: label.clone(),
        original_label: String::new(),
        icon_override: None,
        color_override: None,
        target: String::new(),
        detail: win.detail_with_disambiguation(disambiguate),
        path: format!("Open Windows › {label}"),
        child_count: 0,
        action_kind: LauncherActionKind::FocusWindow {
            window_id: win.window_id,
        },
        pinned: false,
        score,
        section: RowSection::Windows,
        match_ranges: Vec::new(),
        detail_match_ranges: Vec::new(),
        last_launched: None,
    }
}

fn recent_to_row(file: &RecentFile, score: i64) -> DisplayRow {
    DisplayRow {
        provider_id: RECENT_FILE_PROVIDER_ID.to_owned(),
        item_id: file.item_id(),
        kind: MenuKind::RecentFile,
        badge: AppBadge::None,
        icon: if file.is_dir { "folder" } else { "file" }.to_owned(),
        app_icon: String::new(),
        icon_path: None,
        app_id: String::new(),
        label: file.name.clone(),
        original_label: String::new(),
        icon_override: None,
        color_override: None,
        target: String::new(),
        detail: file.subtitle(),
        path: format!("Recent › {}", file.name),
        child_count: 0,
        action_kind: LauncherActionKind::OpenFile {
            path: file.path.clone(),
        },
        pinned: false,
        score,
        section: RowSection::Recent,
        match_ranges: Vec::new(),
        detail_match_ranges: Vec::new(),
        last_launched: None,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::launcher::model::DesktopApp;
    use crate::launcher::routes::build_kylver_menu_tree;

    fn sample_app(desktop_id: &str, name: &str, keywords: &[&str]) -> DesktopApp {
        DesktopApp {
            id: format!("apps.{desktop_id}"),
            desktop_id: desktop_id.to_owned(),
            name: name.to_owned(),
            generic_name: String::new(),
            comment: String::new(),
            exec: desktop_id.to_owned(),
            raw_exec: desktop_id.to_owned(),
            icon_name: desktop_id.to_owned(),
            icon_path: None,
            keywords: keywords.iter().map(|s| (*s).to_owned()).collect(),
            categories: Vec::new(),
            terminal: false,
            startup_wm_class: None,
            badge: AppBadge::None,
            desktop_file: PathBuf::from(format!("/usr/share/applications/{desktop_id}.desktop")),
        }
    }

    fn rows_for(
        tree: &MenuTree,
        pins: &PinStore,
        active_menu: &str,
        query: &str,
    ) -> Vec<DisplayRow> {
        build_display_rows(&DisplayRowRequest {
            tree,
            pins,
            open_windows: &[],
            recent_files: &[],
            active_menu,
            query,
            show_open_windows: true,
        })
    }

    fn window_rows(
        windows: &[OpenWindowEntry],
        active_menu: &str,
        query: &str,
        show_open_windows: bool,
    ) -> Vec<DisplayRow> {
        let tree = build_kylver_menu_tree::<&str>(&[], &[]);
        let pins = PinStore::default();
        build_display_rows(&DisplayRowRequest {
            tree: &tree,
            pins: &pins,
            open_windows: windows,
            recent_files: &[],
            active_menu,
            query,
            show_open_windows,
        })
    }

    #[test]
    fn ranks_exact_prefix_pinned_fuzzy_windows_and_recent_files() {
        let apps = vec![
            sample_app("firefox", "Firefox", &["browser", "web"]),
            sample_app("firefox-dev", "Firefox Developer Edition", &["browser"]),
            sample_app("foot", "Foot Terminal", &["shell"]),
        ];
        let tree = build_kylver_menu_tree(&apps, &["kylver-dark", "tokyo-night"]);
        let pins = PinStore::from_ids(["apps.firefox-dev".to_owned()]);
        let windows = vec![OpenWindowEntry {
            window_id: 9,
            app_id: "firefox".to_owned(),
            title: "Firefox Release Notes".to_owned(),
            workspace_id: 2,
            focused: false,
            floating: false,
            fullscreen: false,
        }];
        let recent = vec![RecentFile {
            path: PathBuf::from("/home/alice/docs/firefox-profile.txt"),
            name: "firefox-profile.txt".to_owned(),
            parent_display: "~/docs".to_owned(),
            is_dir: false,
            modified_unix: 100,
            relative_time: "5 min ago".to_owned(),
        }];

        let rows = build_display_rows(&DisplayRowRequest {
            tree: &tree,
            pins: &pins,
            open_windows: &windows,
            recent_files: &recent,
            active_menu: "root",
            query: "firefox",
            show_open_windows: true,
        });
        assert_eq!(rows[0].item_id, "apps.firefox");
        assert!(rows.iter().any(|r| r.section == RowSection::Windows));
        assert!(rows.iter().any(|r| r.section == RowSection::Recent));

        let tied_apps = vec![
            sample_app("alpha-edit", "Alpha Editor", &[]),
            sample_app("alpha-extra", "Alpha Extras", &[]),
        ];
        let tied_tree = build_kylver_menu_tree::<&str>(&tied_apps, &[]);
        let pinned_second = PinStore::from_ids(["apps.alpha-extra".to_owned()]);
        let tied_rows = rows_for(&tied_tree, &pinned_second, "root", "alpha");
        assert_eq!(tied_rows[0].item_id, "apps.alpha-edit");
        assert!(
            tied_rows
                .iter()
                .any(|r| r.item_id == "apps.alpha-extra" && r.pinned)
        );

        let fuzzy_rows = rows_for(&tree, &PinStore::default(), "root", "ffx");
        assert_eq!(
            fuzzy_rows.first().map(|r| r.item_id.as_str()),
            Some("apps.firefox")
        );
    }

    #[test]
    fn root_home_surfaces_pinned_rows_first() {
        let apps = vec![sample_app("foot", "Foot", &[])];
        let tree = build_kylver_menu_tree(&apps, &["kylver-dark"]);
        let pins = PinStore::from_ids(["apps.foot".to_owned(), "session.lock".to_owned()]);
        let rows = build_display_rows(&DisplayRowRequest {
            tree: &tree,
            pins: &pins,
            open_windows: &[],
            recent_files: &[],
            active_menu: "root",
            query: "",
            show_open_windows: true,
        });
        assert_eq!(rows[0].section, RowSection::Pinned);
        assert_eq!(rows[0].item_id, "apps.foot");
        assert_eq!(rows[1].section, RowSection::Pinned);
        assert_eq!(rows[1].item_id, "session.lock");
        assert_eq!(rows[2].section, RowSection::Main);
        assert_eq!(rows[2].item_id, "apps");
    }

    #[test]
    fn exact_name_beats_partial_pin_match_and_pin_breaks_ties() {
        let apps = vec![
            sample_app("settings", "Kylver Settings", &["settings"]),
            sample_app("foot", "Foot Terminal", &["shell"]),
            sample_app("firefox", "Firefox", &["browser"]),
            sample_app("files", "Files", &["files"]),
        ];
        let tree = build_kylver_menu_tree::<&str>(&apps, &[]);
        let pins = PinStore::from_ids(
            ["apps.settings", "apps.foot", "apps.firefox", "apps.files"]
                .into_iter()
                .map(str::to_owned),
        );
        let recent = vec![RecentFile {
            path: PathBuf::from("/home/kylver/.config/kylver/config.toml"),
            name: "config.toml".to_owned(),
            parent_display: "~/.config/kylver".to_owned(),
            is_dir: false,
            modified_unix: 100,
            relative_time: "1 hr ago".to_owned(),
        }];

        let settings_rows = build_display_rows(&DisplayRowRequest {
            tree: &tree,
            pins: &pins,
            open_windows: &[],
            recent_files: &recent,
            active_menu: "root",
            query: "settings",
            show_open_windows: true,
        });
        assert_eq!(
            settings_rows[..2]
                .iter()
                .map(|r| (r.item_id.as_str(), &r.action_kind))
                .collect::<Vec<_>>(),
            vec![
                ("settings", &LauncherActionKind::OpenSettings { page: None }),
                (
                    "apps.settings",
                    &LauncherActionKind::LaunchApp {
                        app_id: "settings".to_owned(),
                        exec: "settings".to_owned(),
                        terminal: false,
                    }
                ),
            ]
        );

        let fi_rows = build_display_rows(&DisplayRowRequest {
            tree: &tree,
            pins: &pins,
            open_windows: &[],
            recent_files: &recent,
            active_menu: "root",
            query: "fi",
            show_open_windows: true,
        });
        let top_two: Vec<&str> = fi_rows[..2].iter().map(|r| r.label.as_str()).collect();
        assert_eq!(top_two, vec!["Files", "Firefox"]);
        assert!(fi_rows.iter().any(|r| r.label == "Recent Files"));
        assert!(fi_rows.iter().any(|r| r.label == "config.toml"));
    }

    #[test]
    fn pinning_breaks_ties_between_exact_matches() {
        let exact_app = vec![sample_app("exact-settings", "Settings", &[])];
        let exact_tree = build_kylver_menu_tree::<&str>(&exact_app, &[]);
        let exact_pins = PinStore::from_ids(["apps.exact-settings".to_owned()]);
        let tied = build_display_rows(&DisplayRowRequest {
            tree: &exact_tree,
            pins: &exact_pins,
            open_windows: &[],
            recent_files: &[],
            active_menu: "root",
            query: "settings",
            show_open_windows: true,
        });
        assert_eq!(
            (tied[0].item_id.as_str(), tied[1].item_id.as_str()),
            ("apps.exact-settings", "settings")
        );
    }

    #[test]
    fn depth_and_order_never_spill_across_match_tiers() {
        let mut apps = Vec::with_capacity(1_000);
        for i in 0..999 {
            apps.push(sample_app(&format!("filler-{i}"), "Filler App", &[]));
        }
        apps.push(sample_app("settings-exact", "Settings", &[]));
        let tree = build_kylver_menu_tree::<&str>(&apps, &[]);
        let empty_pins = PinStore::default();
        let rows = build_display_rows(&DisplayRowRequest {
            tree: &tree,
            pins: &empty_pins,
            open_windows: &[],
            recent_files: &[],
            active_menu: "root",
            query: "settings",
            show_open_windows: true,
        });
        assert_eq!(rows[0].item_id, "apps.settings-exact");
        assert_eq!(rows[1].item_id, "settings");
        assert!(rows[0].score <= rows[1].score);
    }

    #[test]
    fn builtin_power_route_lists_and_filters_children() {
        let snapshot = LauncherSnapshot::offline();
        assert!(snapshot.menu_tree.get("appearance.themes").is_none());
        let power = snapshot.search("power", "", true);
        assert!(power.iter().all(|r| r.item_id.starts_with("session.")));
        let filtered_power = snapshot.search("power", "reboot", true);
        assert_eq!(
            filtered_power.first().map(|r| r.item_id.as_str()),
            Some("session.reboot")
        );
    }

    struct CustomMockProvider;

    impl SearchProvider for CustomMockProvider {
        fn id(&self) -> &str {
            "ext.mock-notes"
        }

        fn priority(&self) -> u16 {
            200
        }

        fn handles_query(&self, ctx: &SearchContext<'_>) -> bool {
            ctx.trimmed_query.to_ascii_lowercase().contains("firefox")
        }

        fn query(&self, _ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
            vec![DisplayRow {
                provider_id: String::new(),
                item_id: "ext.notes.firefox-bookmarks".to_owned(),
                kind: MenuKind::Action,
                badge: AppBadge::None,
                icon: "file".to_owned(),
                app_icon: String::new(),
                icon_path: None,
                app_id: String::new(),
                label: "Firefox Bookmarks Note".to_owned(),
                original_label: String::new(),
                icon_override: None,
                color_override: None,
                target: String::new(),
                detail: "Extension provider".to_owned(),
                path: "Notes".to_owned(),
                child_count: 0,
                action_kind: LauncherActionKind::OpenModal {
                    modal_id: "ext.notes".to_owned(),
                },
                pinned: false,
                score: 15_000,
                section: RowSection::Extension,
                match_ranges: Vec::new(),
                detail_match_ranges: Vec::new(),
                last_launched: None,
            }]
        }
    }

    fn provider_snapshot() -> LauncherSnapshot {
        use crate::launcher::CommandHistoryStore;

        let apps = vec![
            sample_app("firefox", "Firefox", &["browser"]),
            sample_app("foot", "Foot Terminal", &["shell"]),
        ];
        let tree = build_kylver_menu_tree(&apps, &["kylver-dark", "nord"]);
        let pins = PinStore::from_ids(["apps.foot".to_owned()]);
        let windows = vec![OpenWindowEntry {
            window_id: 42,
            app_id: "firefox".to_owned(),
            title: "Firefox Docs".to_owned(),
            workspace_id: 1,
            focused: false,
            floating: false,
            fullscreen: false,
        }];
        let recent = vec![RecentFile {
            path: PathBuf::from("/home/alice/firefox-notes.md"),
            name: "firefox-notes.md".to_owned(),
            parent_display: "~".to_owned(),
            is_dir: false,
            modified_unix: 200,
            relative_time: "2 min ago".to_owned(),
        }];
        let mut command_history = CommandHistoryStore::default();
        command_history.record("htop", true, 1_000);

        LauncherSnapshot {
            apps,
            open_windows: windows,
            recent_files: recent,
            pins,
            menu_tree: tree,
            command_history,
            path_executables: vec!["htop-custom".to_owned(), "foot".to_owned()],
            ..LauncherSnapshot::default()
        }
    }

    #[test]
    fn provider_registry_merges_builtins_snapshot_command_runner_and_custom_provider() {
        use crate::config::LauncherConfig;

        let snapshot = provider_snapshot();
        let mut registry = built_in_registry();
        assert_eq!(registry.len(), 5);
        registry.register(Arc::new(CustomMockProvider));
        assert_eq!(registry.len(), 6);

        let cfg = LauncherConfig::default();

        // 1. Empty query returns clean browse rows with pins first on root.
        let browse_rows = snapshot.search_with_registry(&registry, "root", "", &cfg);
        assert_eq!(browse_rows[0].section, RowSection::Pinned);
        assert_eq!(browse_rows[0].item_id, "apps.foot");
        assert!(browse_rows.iter().any(|r| r.item_id == "utilities"));

        // 2. Standard query merges MenuTree, OpenWindow, RecentFile, and CustomMockProvider.
        let merged = snapshot.search_with_registry(&registry, "root", "firefox", &cfg);
        assert_eq!(merged[0].item_id, "apps.firefox");
        assert!(merged.iter().any(|r| r.section == RowSection::Windows));
        assert!(merged.iter().any(|r| r.section == RowSection::Recent));
        assert!(
            merged
                .iter()
                .any(|r| r.item_id == "ext.notes.firefox-bookmarks"
                    && r.section == RowSection::Extension)
        );

        // 3. Inline calculator ranks at top when enabled and disappears when disabled.
        let calc_rows = snapshot.search_with_registry(&registry, "root", "6 * 7", &cfg);
        assert_eq!(calc_rows[0].section, RowSection::Calculator);
        assert_eq!(calc_rows[0].label, "42");

        let mut no_calc_cfg = cfg.clone();
        no_calc_cfg.enable_calculator = false;
        let no_calc_rows = snapshot.search_with_registry(&registry, "root", "6 * 7", &no_calc_cfg);
        assert!(
            !no_calc_rows
                .iter()
                .any(|r| r.section == RowSection::Calculator)
        );

        // 4. Exclusive `>` command runner reads directly from snapshot.command_history &
        //    snapshot.path_executables and suppresses non-command providers.
        let cmd_rows = snapshot.search_with_registry(&registry, "root", "> ht", &cfg);
        assert!(cmd_rows.iter().all(|r| r.section == RowSection::Command));
        assert_eq!(cmd_rows[0].item_id, "cmd.run");
        assert!(cmd_rows.iter().any(|r| r.label == "htop"));
        assert!(cmd_rows.iter().any(|r| r.item_id == "cmd.path.htop-custom"));

        let mut no_cmd_cfg = cfg.clone();
        no_cmd_cfg.enable_command_runner = false;
        let no_cmd_rows = snapshot.search_with_registry(&registry, "root", "> ht", &no_cmd_cfg);
        assert!(
            !no_cmd_rows.iter().any(|r| r.section == RowSection::Command),
            "command runner rows must be suppressed when enable_command_runner is false"
        );

        // 5. Modal menu tree items are discoverable via search.
        let clip_rows = snapshot.search_with_registry(&registry, "root", "clipboard", &cfg);
        assert!(clip_rows.iter().any(|r| r.item_id == "utilities.clipboard"
            && r.action_kind
                == LauncherActionKind::OpenModal {
                    modal_id: "kylver.clipboard".to_owned(),
                }));
    }

    #[test]
    fn duplicate_windows_include_window_id_only_when_needed() {
        let windows = vec![
            OpenWindowEntry {
                window_id: 103,
                app_id: "spotify".to_owned(),
                title: "Spotify".to_owned(),
                workspace_id: 1,
                focused: false,
                floating: false,
                fullscreen: false,
            },
            OpenWindowEntry {
                window_id: 104,
                app_id: "spotify".to_owned(),
                title: "Spotify".to_owned(),
                workspace_id: 1,
                focused: true,
                floating: false,
                fullscreen: false,
            },
            OpenWindowEntry {
                window_id: 105,
                app_id: "spotify".to_owned(),
                title: "Spotify".to_owned(),
                workspace_id: 2,
                focused: false,
                floating: false,
                fullscreen: false,
            },
        ];
        let searched = window_rows(&windows, "root", "spotify", true);
        let browse = window_rows(&windows, "windows", "", true);
        assert!(
            window_rows(&windows, "windows", "", false).is_empty(),
            "disabled open windows must return no browse rows"
        );
        for rows in [searched, browse] {
            let detail = |id: &str| {
                rows.iter()
                    .find(|r| r.item_id == id)
                    .map(|r| r.detail.as_str())
            };
            assert_eq!(
                detail("window.103"),
                Some("Workspace 1 · spotify · Window #103")
            );
            assert_eq!(
                detail("window.104"),
                Some("Workspace 1 · spotify · Focused · Window #104")
            );
            assert_eq!(detail("window.105"), Some("Workspace 2 · spotify"));
        }
    }

    fn settings_test_tree() -> MenuTree {
        let apps = vec![
            sample_app("firefox", "Firefox", &["browser"]),
            sample_app("files", "Files", &["files"]),
            sample_app("notes", "Notes", &["notes"]),
        ];
        build_kylver_menu_tree::<&str>(&apps, &[])
    }

    struct SettingsHitCase<'a> {
        query: &'a str,
        item_id: &'a str,
        page: Option<&'a str>,
        detail: String,
    }

    #[track_caller]
    fn assert_single_settings_hit(tree: &MenuTree, case: &SettingsHitCase<'_>) {
        let empty_pins = PinStore::default();
        let rows = build_display_rows(&DisplayRowRequest {
            tree,
            pins: &empty_pins,
            open_windows: &[],
            recent_files: &[],
            active_menu: "root",
            query: case.query,
            show_open_windows: true,
        });
        assert_eq!(
            rows.len(),
            1,
            "expected single row for `{}`, got {rows:?}",
            case.query
        );
        let row = &rows[0];
        assert_eq!(
            (&*row.item_id, &row.action_kind, &*row.detail),
            (
                case.item_id,
                &LauncherActionKind::OpenSettings {
                    page: case.page.map(str::to_owned),
                },
                case.detail.as_str(),
            )
        );
    }

    #[test]
    fn settings_direct_destinations_and_alias_explanations() {
        let tree = settings_test_tree();
        let settings_desc =
            "Configure appearance, bar, launcher, notifications, keybinds, and extensions";
        let cases = [
            SettingsHitCase {
                query: "notification",
                item_id: "settings.notifications",
                page: Some("notifications"),
                detail: "Settings · Anchor, decks, timeouts, rules".to_owned(),
            },
            SettingsHitCase {
                query: "notifications",
                item_id: "settings.notifications",
                page: Some("notifications"),
                detail: "Settings · Anchor, decks, timeouts, rules".to_owned(),
            },
            SettingsHitCase {
                query: "notifications,",
                item_id: "settings.notifications",
                page: Some("notifications"),
                detail: "Settings · Anchor, decks, timeouts, rules".to_owned(),
            },
            SettingsHitCase {
                query: "keybinds",
                item_id: "settings.keybinds",
                page: Some("keybinds"),
                detail: "Settings · Keyboard shortcuts, chords & keybinds.luau".to_owned(),
            },
            SettingsHitCase {
                query: "keyboard shortcuts",
                item_id: "settings.keybinds",
                page: Some("keybinds"),
                detail: "Settings · Keyboard shortcuts, chords & keybinds.luau".to_owned(),
            },
            SettingsHitCase {
                query: "keyboard, shortcuts",
                item_id: "settings.keybinds",
                page: Some("keybinds"),
                detail: "Settings · Keyboard shortcuts, chords & keybinds.luau".to_owned(),
            },
            SettingsHitCase {
                query: "dnd",
                item_id: "settings.notifications",
                page: Some("notifications"),
                detail: "Settings · Matches \"dnd\"".to_owned(),
            },
            SettingsHitCase {
                query: "preferences",
                item_id: "settings",
                page: None,
                detail: format!("Matches \"preferences\" · {settings_desc}"),
            },
            SettingsHitCase {
                query: "control-center",
                item_id: "settings",
                page: None,
                detail: format!("Matches \"control-center\" · {settings_desc}"),
            },
        ];

        for case in &cases {
            assert_single_settings_hit(&tree, case);
        }
    }

    #[test]
    fn punctuated_queries_preserve_label_match_tiers() {
        let tree = settings_test_tree();
        let notifications = tree
            .get("settings.notifications")
            .expect("settings.notifications should exist");
        let keybinds = tree
            .get("settings.keybinds")
            .expect("settings.keybinds should exist");
        assert_eq!(
            rank_menu_entry(notifications, "notifications,", "notifications")
                .expect("exact match")
                .tier_base,
            TIER_EXACT
        );
        assert_eq!(
            rank_menu_entry(keybinds, "keybind,", "keybind")
                .expect("prefix match")
                .tier_base,
            TIER_NAME
        );

        assert_single_settings_hit(
            &tree,
            &SettingsHitCase {
                query: "keybind,",
                item_id: "settings.keybinds",
                page: Some("keybinds"),
                detail: "Settings · Keyboard shortcuts, chords & keybinds.luau".to_owned(),
            },
        );

        let apps_with_alias = vec![sample_app("notif-alias", "Alerts Hub", &["notifications"])];
        let alias_tree = build_kylver_menu_tree::<&str>(&apps_with_alias, &[]);
        let empty_pins = PinStore::default();
        let ranked = build_display_rows(&DisplayRowRequest {
            tree: &alias_tree,
            pins: &empty_pins,
            open_windows: &[],
            recent_files: &[],
            active_menu: "root",
            query: "notifications,",
            show_open_windows: true,
        });
        let ids: Vec<&str> = ranked.iter().map(|r| r.item_id.as_str()).collect();
        assert_eq!(ids, vec!["settings.notifications", "apps.notif-alias"]);
        assert!(ranked[0].score < ranked[1].score);
    }

    #[test]
    fn settings_punctuation_and_short_prefixes_preserve_natural_matches() {
        let tree = settings_test_tree();
        let empty_pins = PinStore::default();
        let search = |q: &str| {
            build_display_rows(&DisplayRowRequest {
                tree: &tree,
                pins: &empty_pins,
                open_windows: &[],
                recent_files: &[],
                active_menu: "root",
                query: q,
                show_open_windows: true,
            })
        };

        let appearance = search("appearance");
        let appearance_summary: Vec<(&str, &str)> = appearance
            .iter()
            .map(|r| (r.item_id.as_str(), r.detail.as_str()))
            .collect();
        assert_eq!(
            appearance_summary,
            vec![
                ("appearance", "Themes and visual styling"),
                (
                    "settings.appearance",
                    "Settings · Theme, font, roundness, glow",
                ),
            ]
        );

        let description_hits = [
            ("configure", "settings"),
            ("suspend", "session"),
            ("history", "utilities"),
        ];
        for (query, expected_id) in description_hits {
            assert!(
                search(query).iter().any(|r| r.item_id == expected_id),
                "expected `{expected_id}` for description word `{query}`"
            );
        }

        assert!(search(",").is_empty() && search("...").is_empty());

        for query in ["on", "on,", ",on,", "bi,", "on, al"] {
            let rows = search(query);
            assert!(
                !rows.iter().any(|r| matches!(
                    r.item_id.as_str(),
                    "settings.notifications" | "settings.extensions" | "settings.keybinds"
                )),
                "unexpected direct settings hit for short query `{query}`: {rows:?}"
            );
        }

        assert!(
            search("no,")
                .iter()
                .any(|r| r.item_id == "settings.notifications")
        );

        let no_rows = search("no");
        assert!(
            no_rows.first().map(|r| r.item_id.as_str()) == Some("apps.notes")
                && !no_rows.iter().any(|r| r.item_id == "settings")
        );

        let fi_rows = search("fi");
        let fi_top: Vec<&str> = fi_rows[..2].iter().map(|r| r.item_id.as_str()).collect();
        assert!(
            fi_top == vec!["apps.files", "apps.firefox"]
                && !fi_rows.iter().any(|r| r.item_id.starts_with("settings."))
        );
    }

    #[test]
    fn fzf_frecency_ranking_with_three_terminals_and_fixed_clock() {
        let now = 10_000_000u64;
        let apps = vec![
            sample_app("ghostty", "Ghostty", &["terminal"]),
            sample_app("alpha-term", "Alpha Terminal", &[]),
            sample_app("beta-term", "Beta Terminal", &[]),
            sample_app("gamma-term", "Gamma Terminal", &[]),
            sample_app("calculator", "Calculator", &["math"]),
        ];
        let tree = build_kylver_menu_tree::<&str>(&apps, &[]);
        let history = LauncherHistoryStore::in_memory();
        // Make Alpha stale with high launch count, Beta unused.
        for i in 0..10 {
            history.record_at("alpha-term", now - 30 * 24 * 3600 + i);
        }
        let snapshot = LauncherSnapshot {
            apps,
            menu_tree: tree,
            launcher_history: history.clone(),
            ..LauncherSnapshot::default()
        };
        let registry = built_in_registry();
        let cfg = crate::config::LauncherConfig::default();

        // ghst finds Ghostty and highlights matched chars.
        let search_at = |query: &str, at: u64| {
            snapshot.search_with_registry_at(&crate::launcher::SearchRequest {
                registry: &registry,
                active_menu: "root",
                query,
                cfg: &cfg,
                now_unix: at,
            })
        };
        let ghst = search_at("ghst", now);
        assert_eq!(ghst[0].item_id, "apps.ghostty");
        assert_eq!(ghst[0].match_ranges, vec![(0, 2), (3, 5)]);
        assert!(!ghst.iter().any(|r| r.item_id == "apps.calculator"));

        // Exact Ghostty wins over secondary keyword match regardless of frecency.
        history.record_at("gamma-term", now);
        let exact = search_at("Ghostty", now);
        assert_eq!(exact[0].item_id, "apps.ghostty");

        // Equal `terminal` matches: opening Gamma moves it above stale Alpha.
        let term_now = search_at("terminal", now);
        let pos = |rows: &[DisplayRow], id: &str| {
            rows.iter()
                .position(|r| r.item_id == id)
                .unwrap_or_else(|| panic!("missing row {id}"))
        };
        assert!(pos(&term_now, "apps.gamma-term") < pos(&term_now, "apps.alpha-term"));
        // Exact keyword/secondary match for Ghostty stays below name matches and highlights keyword.
        assert!(pos(&term_now, "apps.alpha-term") < pos(&term_now, "apps.ghostty"));
        let ghostty_term = &term_now[pos(&term_now, "apps.ghostty")];
        assert!(ghostty_term.detail.contains("terminal"));
        assert!(!ghostty_term.detail_match_ranges.is_empty());

        // Fuzzy keyword subsequence also highlights the matched keyword.
        let trm_rows = search_at("trm", now);
        let ghostty_trm = &trm_rows[pos(&trm_rows, "apps.ghostty")];
        assert!(!ghostty_trm.detail_match_ranges.is_empty());

        // Advancing clock 24h decays Gamma's recency advantage below Alpha's higher count.
        let term_later = search_at("terminal", now + 24 * 3600);
        assert!(pos(&term_later, "apps.alpha-term") < pos(&term_later, "apps.gamma-term"));
    }

    #[test]
    fn secondary_highlights_propagate_for_windows_and_recent_files() {
        let windows = vec![OpenWindowEntry {
            window_id: 1,
            app_id: "org.wezfurlong.wezterm".to_owned(),
            title: "Editor".to_owned(),
            workspace_id: 3,
            focused: false,
            floating: false,
            fullscreen: false,
        }];
        let win_rows = search_open_window_rows(&windows, "root", "wezterm", true);
        assert_eq!(win_rows.len(), 1);
        assert!(win_rows[0].match_ranges.is_empty());
        assert!(!win_rows[0].detail_match_ranges.is_empty());
        for &(s, e) in &win_rows[0].detail_match_ranges {
            assert!(
                win_rows[0].detail.is_char_boundary(s) && win_rows[0].detail.is_char_boundary(e)
            );
        }

        let recent = vec![RecentFile {
            path: PathBuf::from("/home/alice/projects/roadmap.md"),
            name: "roadmap.md".to_owned(),
            parent_display: "~/projects".to_owned(),
            is_dir: false,
            modified_unix: 100,
            relative_time: "5 min ago".to_owned(),
        }];
        let rec_rows = search_recent_file_rows(&recent, "root", "projects");
        assert_eq!(rec_rows.len(), 1);
        assert!(rec_rows[0].match_ranges.is_empty());
        assert!(!rec_rows[0].detail_match_ranges.is_empty());
        let (s, e) = rec_rows[0].detail_match_ranges[0];
        assert_eq!(&rec_rows[0].detail[s..e], "projects");
    }
}
