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
        search_menu_tree_rows(
            &ctx.snapshot.menu_tree,
            &ctx.snapshot.pins,
            active,
            ctx.trimmed_query,
        )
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

    fn handles_query(&self, ctx: &SearchContext<'_>) -> bool {
        if ctx.trimmed_query.is_empty() || !ctx.show_open_windows {
            return false;
        }
        let active = resolve_active_menu(&ctx.snapshot.menu_tree, ctx.active_menu);
        active == "root" || active == "windows"
    }

    fn query(&self, ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
        if ctx.trimmed_query.is_empty() || !ctx.show_open_windows {
            return Vec::new();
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

    fn handles_query(&self, ctx: &SearchContext<'_>) -> bool {
        if ctx.trimmed_query.is_empty() {
            return false;
        }
        let active = resolve_active_menu(&ctx.snapshot.menu_tree, ctx.active_menu);
        active == "root" || active == "recent"
    }

    fn query(&self, ctx: &SearchContext<'_>) -> Vec<DisplayRow> {
        if ctx.trimmed_query.is_empty() {
            return Vec::new();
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
        registry.register(Arc::new(CalculatorProvider::new()));
        registry.register(Arc::new(CommandRunnerProvider::from_snapshot()));
        registry.register(Arc::new(MenuTreeProvider::new()));
        registry.register(Arc::new(OpenWindowProvider::new()));
        registry.register(Arc::new(RecentFileProvider::new()));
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

fn word_prefix_matches(needle: &str, text: &str) -> bool {
    search_words(text).any(|word| word.starts_with(needle))
}

fn description_text_matches(query: &str, text: &str) -> bool {
    let mut saw_term = false;
    for term in search_words(query) {
        saw_term = true;
        if !term_matches_description(term, text) {
            return false;
        }
    }
    saw_term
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

const TIER_STRIDE: i64 = 1_000;
const MAX_DEPTH_KEY: i64 = 20;
const MAX_ORDER_KEY: i64 = 799;
const MAX_INDEX_KEY: i64 = 999;

const MATCH_TIER_EXACT: i64 = 0;
const MATCH_TIER_WORD: i64 = 10;
const MATCH_TIER_PREFIX: i64 = 20;
const MATCH_TIER_WORD_PREFIX: i64 = 30;
const MATCH_TIER_SUBSTRING: i64 = 40;
const MATCH_TIER_EXTRA: i64 = 50;
const MATCH_TIER_ALL_TERMS: i64 = 60;
const MATCH_TIER_FUZZY: i64 = 70;

const BIAS_PINNED_APP: i64 = 0;
const BIAS_PINNED_ITEM: i64 = 1;
const BIAS_WINDOW_UNFOCUSED: i64 = 2;
const BIAS_WINDOW_FOCUSED: i64 = 3;
const BIAS_APP: i64 = 4;
const BIAS_CONTAINER: i64 = 5;
const BIAS_ACTION: i64 = 6;
const BIAS_RECENT: i64 = 7;

/// Computes multi-tier search rank for a [`MenuItem`] (lower is better), ranking match quality
/// strictly above item kind and pinning, then using pinning and kind as tie-breakers.
#[must_use]
pub fn search_score(tree: &MenuTree, entry: &MenuItem, query: &str, pinned: bool) -> i64 {
    score_with_tier(tree, entry, match_tier(entry, query), pinned)
}

fn menu_item_bias(entry: &MenuItem, pinned: bool) -> i64 {
    match (pinned, entry.kind, entry.is_container()) {
        (true, MenuKind::App, _) => BIAS_PINNED_APP,
        (true, _, _) => BIAS_PINNED_ITEM,
        (false, MenuKind::App, _) => BIAS_APP,
        (false, _, true) => BIAS_CONTAINER,
        (false, _, false) => BIAS_ACTION,
    }
}

fn name_text_matches(name_text: &str, needle: &str) -> bool {
    if name_text.contains(needle) {
        return true;
    }
    let normalized = normalize_phrase(needle);
    !normalized.is_empty() && name_text.contains(&normalized)
}

fn match_tier(entry: &MenuItem, query: &str) -> i64 {
    let needle = query.trim().to_lowercase();
    let label = entry.label.to_lowercase();
    let name_text = name_search_text(entry);
    let description_text = entry.description.to_lowercase();
    let normalized = normalize_phrase(&needle);
    let label_tier = if normalized.is_empty() {
        label_match_tier(&label, &needle)
    } else {
        label_match_tier(&normalize_phrase(&label), &normalized)
    };

    label_tier
        .or_else(|| name_text_matches(&name_text, &needle).then_some(MATCH_TIER_EXTRA))
        .or_else(|| {
            description_text_matches(&needle, &description_text).then_some(MATCH_TIER_ALL_TERMS)
        })
        .unwrap_or_else(|| {
            fuzzy_subsequence_score(&needle, &label)
                .unwrap_or(90)
                .max(MATCH_TIER_FUZZY)
        })
}

fn label_match_tier(label: &str, needle: &str) -> Option<i64> {
    if label == needle {
        Some(MATCH_TIER_EXACT)
    } else if term_in_search_words(needle, label) {
        Some(MATCH_TIER_WORD)
    } else if label.starts_with(needle) {
        Some(MATCH_TIER_PREFIX)
    } else if word_prefix_matches(needle, label) {
        Some(MATCH_TIER_WORD_PREFIX)
    } else if label.contains(needle) {
        Some(MATCH_TIER_SUBSTRING)
    } else {
        None
    }
}

fn normalize_phrase(value: &str) -> String {
    search_words(value)
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

fn alias_matches_terms(alias_norm: &str, terms: &[&str]) -> bool {
    !terms.is_empty()
        && terms
            .iter()
            .all(|term| term_matches_description(term, alias_norm))
}

fn matched_alias_topic(entry: &MenuItem, trimmed_query: &str) -> Option<String> {
    let query_norm = normalize_phrase(trimmed_query);
    if query_norm.is_empty() {
        return None;
    }
    let label_norm = normalize_phrase(&entry.label);
    let terms: Vec<&str> = query_norm.split_whitespace().collect();
    let candidates: Vec<String> = entry
        .aliases
        .iter()
        .map(|alias| normalize_phrase(alias))
        .filter(|norm| !norm.is_empty() && norm != &label_norm)
        .collect();

    candidates
        .iter()
        .find(|norm| norm.as_str() == query_norm)
        .or_else(|| {
            candidates
                .iter()
                .find(|norm| alias_matches_terms(norm, &terms))
        })
        .or_else(|| candidates.iter().find(|norm| norm.contains(&query_norm)))
        .cloned()
}

fn search_row_detail(tree: &MenuTree, entry: &MenuItem, trimmed_query: &str, tier: i64) -> String {
    let parent_path = tree.parent_path_for(&entry.id);
    if entry.kind == MenuKind::App {
        return if !entry.description.is_empty() {
            entry.description.clone()
        } else {
            parent_path
        };
    }

    if tier > MATCH_TIER_SUBSTRING
        && let Some(topic) = matched_alias_topic(entry, trimmed_query)
    {
        return format_alias_detail(&parent_path, &entry.description, &topic);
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

fn format_alias_detail(parent_path: &str, description: &str, topic: &str) -> String {
    if !parent_path.is_empty() {
        format!("{parent_path} · Matches \"{topic}\"")
    } else if !description.is_empty() {
        format!("Matches \"{topic}\" · {description}")
    } else {
        format!("Matches \"{topic}\"")
    }
}

fn should_skip_redundant_settings(
    entry: &MenuItem,
    tier: i64,
    has_settings_child_match: bool,
) -> bool {
    entry.id == "settings" && has_settings_child_match && tier > MATCH_TIER_EXTRA
}

fn score_text_candidate(
    needle: &str,
    label: &str,
    extra_haystack: &str,
    base_bias: i64,
) -> Option<i64> {
    let label_lower = label.to_lowercase();
    let extra_lower = extra_haystack.to_lowercase();
    let combined = format!("{label_lower} {extra_lower}");

    let terms_ok = needle
        .split_whitespace()
        .all(|term| combined.contains(term));

    let tier = if label_lower == needle {
        MATCH_TIER_EXACT
    } else if term_in_search_words(needle, &label_lower) {
        MATCH_TIER_WORD
    } else if label_lower.starts_with(needle) {
        MATCH_TIER_PREFIX
    } else if word_prefix_matches(needle, &label_lower) {
        MATCH_TIER_WORD_PREFIX
    } else if label_lower.contains(needle) {
        MATCH_TIER_SUBSTRING
    } else if extra_lower.contains(needle) {
        MATCH_TIER_EXTRA
    } else if terms_ok {
        MATCH_TIER_ALL_TERMS
    } else {
        fuzzy_subsequence_score(needle, &label_lower)?.max(MATCH_TIER_FUZZY)
    };

    Some(tier.saturating_add(base_bias).saturating_mul(TIER_STRIDE))
}

fn resolve_active_menu<'a>(tree: &MenuTree, active_menu: &'a str) -> &'a str {
    match active_menu {
        "windows" | "recent" => active_menu,
        "power" if tree.get("session").is_some() => "session",
        other if tree.get(other).is_some() => other,
        _ => "root",
    }
}

/// Builds ordered [`DisplayRow`] items for `active_menu` and `query` across Apps, Open Windows,
/// Recent Files, and System Menu items.
#[must_use]
pub fn build_display_rows(
    tree: &MenuTree,
    pins: &PinStore,
    open_windows: &[OpenWindowEntry],
    recent_files: &[RecentFile],
    active_menu: &str,
    query: &str,
    show_open_windows: bool,
) -> Vec<DisplayRow> {
    let active = resolve_active_menu(tree, active_menu);
    let trimmed = query.trim();

    if !trimmed.is_empty() {
        let mut results = search_menu_tree_rows(tree, pins, active, trimmed);
        results.extend(search_open_window_rows(
            open_windows,
            active,
            trimmed,
            show_open_windows,
        ));
        results.extend(search_recent_file_rows(recent_files, active, trimmed));
        results.sort_by(|a, b| {
            a.score
                .cmp(&b.score)
                .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
                .then_with(|| a.item_id.cmp(&b.item_id))
        });
        return results;
    }

    if active == "windows" {
        if !show_open_windows {
            return Vec::new();
        }
        let duplicates = window_duplicate_counts(open_windows);
        return open_windows
            .iter()
            .enumerate()
            .map(|(idx, win)| {
                let disambiguate = is_duplicate_window(win, &duplicates);
                window_to_row(win, i64::try_from(idx).unwrap_or(0), disambiguate)
            })
            .collect();
    }

    if active == "recent" {
        return recent_files
            .iter()
            .enumerate()
            .map(|(idx, file)| recent_to_row(file, i64::try_from(idx).unwrap_or(0)))
            .collect();
    }

    browse_menu_rows(tree, pins, active)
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
    build_display_rows(
        &snapshot.menu_tree,
        &snapshot.pins,
        &snapshot.open_windows,
        &snapshot.recent_files,
        active_menu,
        query,
        show_open_windows,
    )
}

fn search_menu_tree_rows(
    tree: &MenuTree,
    pins: &PinStore,
    active: &str,
    trimmed_query: &str,
) -> Vec<DisplayRow> {
    if matches!(active, "windows" | "recent") {
        return Vec::new();
    }
    let matched: Vec<(&MenuItem, i64)> = tree
        .order
        .iter()
        .filter_map(|id| tree.get(id))
        .filter(|entry| entry.id != "root" && tree.is_descendant_of(&entry.id, active))
        .filter(|entry| matches_query(entry, trimmed_query))
        .map(|entry| (entry, match_tier(entry, trimmed_query)))
        .collect();
    let has_settings_child_match = matched.iter().any(|(entry, _)| entry.parent == "settings");

    let mut results = Vec::with_capacity(matched.len());
    for (entry, tier) in matched {
        if should_skip_redundant_settings(entry, tier, has_settings_child_match) {
            continue;
        }
        let pinned = pins.is_pinned(&entry.id);
        let detail = search_row_detail(tree, entry, trimmed_query, tier);
        let score = score_with_tier(tree, entry, tier, pinned);
        let placement = RowPlacement {
            score,
            section: search_section(entry, active),
            pinned,
        };
        results.push(make_display_row(tree, entry, detail, placement));
    }
    results
}

fn score_with_tier(tree: &MenuTree, entry: &MenuItem, tier: i64, pinned: bool) -> i64 {
    let bias = menu_item_bias(entry, pinned);
    let depth = i64::try_from(tree.depth_for(&entry.id))
        .unwrap_or(MAX_DEPTH_KEY)
        .min(MAX_DEPTH_KEY);
    let order = i64::try_from(entry.order)
        .unwrap_or(MAX_ORDER_KEY)
        .min(MAX_ORDER_KEY);
    tier.saturating_add(bias)
        .saturating_mul(TIER_STRIDE)
        .saturating_add(depth.saturating_mul(10))
        .saturating_add(order)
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

fn search_open_window_rows(
    open_windows: &[OpenWindowEntry],
    active: &str,
    trimmed_query: &str,
    show_open_windows: bool,
) -> Vec<DisplayRow> {
    if !show_open_windows || !matches!(active, "root" | "windows") {
        return Vec::new();
    }
    let needle = trimmed_query.to_lowercase();
    let duplicates = window_duplicate_counts(open_windows);
    let mut results = Vec::new();
    for (idx, win) in open_windows.iter().enumerate() {
        let label = win.display_label();
        let extra = format!(
            "{} {} workspace {}",
            searchable_token(&win.app_id),
            win.app_id,
            win.workspace_id
        );
        let bias = if win.focused {
            BIAS_WINDOW_FOCUSED
        } else {
            BIAS_WINDOW_UNFOCUSED
        };
        if let Some(base_score) = score_text_candidate(&needle, &label, &extra, bias) {
            let idx_key = i64::try_from(idx)
                .unwrap_or(MAX_INDEX_KEY)
                .min(MAX_INDEX_KEY);
            let score = base_score.saturating_add(idx_key);
            let disambiguate = is_duplicate_window(win, &duplicates);
            results.push(window_to_row(win, score, disambiguate));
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
    let needle = trimmed_query.to_lowercase();
    let mut results = Vec::new();
    for (idx, file) in recent_files.iter().enumerate() {
        let extra = searchable_token(&file.parent_display);
        if let Some(base_score) = score_text_candidate(&needle, &file.name, &extra, BIAS_RECENT) {
            let idx_key = i64::try_from(idx)
                .unwrap_or(MAX_INDEX_KEY)
                .min(MAX_INDEX_KEY);
            let score = base_score.saturating_add(idx_key);
            results.push(recent_to_row(file, score));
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
        target,
        detail,
        path: tree.path_for(&entry.id),
        child_count,
        action_kind: entry.action_kind.clone(),
        pinned: placement.pinned,
        score: placement.score,
        section: placement.section,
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

        // Exact match ("Firefox") must rank above prefix ("Firefox Developer Edition"),
        // open window, and recent file.
        let rows = build_display_rows(&tree, &pins, &windows, &recent, "root", "firefox", true);
        assert_eq!(rows[0].item_id, "apps.firefox");
        assert!(rows.iter().any(|r| r.section == RowSection::Windows));
        assert!(rows.iter().any(|r| r.section == RowSection::Recent));

        // Pinned prefix item gets boosted over unpinned peer in same tier.
        let tied_apps = vec![
            sample_app("alpha-edit", "Alpha Editor", &[]),
            sample_app("alpha-extra", "Alpha Extras", &[]),
        ];
        let tied_tree = build_kylver_menu_tree::<&str>(&tied_apps, &[]);
        let pinned_second = PinStore::from_ids(["apps.alpha-extra".to_owned()]);
        let tied_rows =
            build_display_rows(&tied_tree, &pinned_second, &[], &[], "root", "alpha", true);
        assert_eq!(tied_rows[0].item_id, "apps.alpha-extra");
        assert!(tied_rows[0].pinned);

        // Fuzzy subsequence match ("ffx" -> "Firefox").
        let fuzzy_rows =
            build_display_rows(&tree, &PinStore::default(), &[], &[], "root", "ffx", true);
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
        let rows = build_display_rows(&tree, &pins, &[], &[], "root", "", true);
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

        let settings_rows =
            build_display_rows(&tree, &pins, &[], &recent, "root", "settings", true);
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

        let fi_rows = build_display_rows(&tree, &pins, &[], &recent, "root", "fi", true);
        let labels: Vec<&str> = fi_rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(
            (
                labels,
                fi_rows[2].score < fi_rows[3].score,
                fi_rows[4].score < fi_rows[5].score
            ),
            (
                vec![
                    "Firefox",
                    "Files",
                    "Recent Files",
                    "config.toml",
                    "Settings",
                    "Foot Terminal"
                ],
                true,
                true
            )
        );
    }

    #[test]
    fn pinning_breaks_ties_between_exact_matches() {
        let exact_app = vec![sample_app("exact-settings", "Settings", &[])];
        let exact_tree = build_kylver_menu_tree::<&str>(&exact_app, &[]);
        let exact_pins = PinStore::from_ids(["apps.exact-settings".to_owned()]);
        let tied = build_display_rows(&exact_tree, &exact_pins, &[], &[], "root", "settings", true);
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
        let rows = build_display_rows(
            &tree,
            &PinStore::default(),
            &[],
            &[],
            "root",
            "settings",
            true,
        );
        assert_eq!(rows[0].item_id, "apps.settings-exact");
        assert_eq!(rows[1].item_id, "settings");
        assert!(rows[0].score < rows[1].score);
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
        let tree = build_kylver_menu_tree::<&str>(&[], &[]);
        let pins = PinStore::default();

        let searched = build_display_rows(&tree, &pins, &windows, &[], "root", "spotify", true);
        let browse = build_display_rows(&tree, &pins, &windows, &[], "windows", "", true);
        assert!(
            build_display_rows(&tree, &pins, &windows, &[], "windows", "", false).is_empty(),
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
        let rows = build_display_rows(
            tree,
            &PinStore::default(),
            &[],
            &[],
            "root",
            case.query,
            true,
        );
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
                detail: "Settings · Matches \"keyboard shortcuts\"".to_owned(),
            },
            SettingsHitCase {
                query: "keyboard, shortcuts",
                item_id: "settings.keybinds",
                page: Some("keybinds"),
                detail: "Settings · Matches \"keyboard shortcuts\"".to_owned(),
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
                detail: format!("Matches \"control center\" · {settings_desc}"),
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
            match_tier(notifications, "notifications,"),
            MATCH_TIER_EXACT
        );
        assert_eq!(match_tier(keybinds, "keybind,"), MATCH_TIER_PREFIX);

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
        let ranked = build_display_rows(
            &alias_tree,
            &PinStore::default(),
            &[],
            &[],
            "root",
            "notifications,",
            true,
        );
        let ids: Vec<&str> = ranked.iter().map(|r| r.item_id.as_str()).collect();
        assert_eq!(ids, vec!["settings.notifications", "apps.notif-alias"]);
        assert!(ranked[0].score < ranked[1].score);
    }

    #[test]
    fn settings_punctuation_and_short_prefixes_preserve_natural_matches() {
        let tree = settings_test_tree();
        let search =
            |q: &str| build_display_rows(&tree, &PinStore::default(), &[], &[], "root", q, true);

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
            fi_top == vec!["apps.firefox", "apps.files"]
                && !fi_rows.iter().any(|r| r.item_id.starts_with("settings."))
        );
    }
}
