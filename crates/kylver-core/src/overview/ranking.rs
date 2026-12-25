// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;

use super::*;

struct ScoredWindow<'a> {
    win: &'a GlobalOverviewWindow,
    score: i32,
    canonical_order: usize,
}

fn non_empty_trimmed(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

#[derive(Clone, Copy)]
struct AppIdNeedle<'a> {
    raw: &'a str,
    leaf: Option<&'a str>,
}

impl<'a> AppIdNeedle<'a> {
    fn from_raw(value: &'a str) -> Option<Self> {
        let raw = non_empty_trimmed(value)?;
        let leaf = raw.rsplit(['.', '/']).next().and_then(non_empty_trimmed);
        Some(Self { raw, leaf })
    }

    fn matches_entry(self, entry: &AppCatalogEntry) -> bool {
        [
            entry.app_id.as_str(),
            entry.desktop_id.as_str(),
            entry.exec_basename.as_str(),
        ]
        .into_iter()
        .filter_map(AppIdNeedle::from_raw)
        .any(|cand| {
            cand.raw.eq_ignore_ascii_case(self.raw)
                || cand.leaf.is_some_and(|cand_leaf| {
                    cand_leaf.eq_ignore_ascii_case(self.raw)
                        || self
                            .leaf
                            .is_some_and(|nl| cand_leaf.eq_ignore_ascii_case(nl))
                })
        })
    }
}

fn window_matches_catalog_entry(win: &GlobalOverviewWindow, entry: &AppCatalogEntry) -> bool {
    AppIdNeedle::from_raw(&win.app_id).is_some_and(|needle| needle.matches_entry(entry))
}

fn is_secondary_exact_mode(matched_windows: &[ScoredWindow<'_>]) -> bool {
    matched_windows
        .first()
        .is_some_and(|m| m.score >= GOOD_WINDOW_MATCH_THRESHOLD)
}

fn ranked_windows<'a>(
    sections: &'a [GlobalOverviewSectionInput],
    trimmed: &str,
) -> Vec<ScoredWindow<'a>> {
    let mut matched_windows = Vec::new();
    let mut canonical_order = 0usize;
    for sec in sections {
        for win in &sec.windows {
            if let Some(score) = score_overview_window_fuzzy(trimmed, &win.title, &win.app_id) {
                matched_windows.push(ScoredWindow {
                    win,
                    score,
                    canonical_order,
                });
            }
            canonical_order += 1;
        }
    }

    matched_windows.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.win.stashed.cmp(&b.win.stashed))
            .then_with(|| a.win.workspace.cmp(&b.win.workspace))
            .then_with(|| a.canonical_order.cmp(&b.canonical_order))
    });
    matched_windows
}

fn filter_matching_apps<'a>(
    app_catalog: &'a [AppCatalogEntry],
    trimmed: &str,
    matched_windows: &[ScoredWindow<'_>],
) -> Vec<(&'a AppCatalogEntry, i32)> {
    let secondary_exact_only = is_secondary_exact_mode(matched_windows);
    app_catalog
        .iter()
        .filter_map(|app| {
            let score = score_app_catalog_entry(trimmed, app)?;
            if secondary_exact_only {
                let from_other_app = !matched_windows
                    .iter()
                    .any(|m| window_matches_catalog_entry(m.win, app));
                (score == EXACT_MATCH_SCORE && from_other_app).then_some((app, score))
            } else {
                (score >= GOOD_APP_MATCH_THRESHOLD).then_some((app, score))
            }
        })
        .collect()
}

fn ranked_apps<'a>(
    app_catalog: &'a [AppCatalogEntry],
    trimmed: &str,
    max_ghosts: usize,
    matched_windows: &[ScoredWindow<'_>],
) -> Vec<&'a AppCatalogEntry> {
    if max_ghosts == 0 {
        return Vec::new();
    }
    let mut matched_apps = filter_matching_apps(app_catalog, trimmed, matched_windows);

    matched_apps.sort_by(|(a_app, a_score), (b_app, b_score)| {
        b_score
            .cmp(a_score)
            .then_with(|| b_app.pinned.cmp(&a_app.pinned))
            .then_with(|| b_app.recent_rank.cmp(&a_app.recent_rank))
            .then_with(|| a_app.name.to_lowercase().cmp(&b_app.name.to_lowercase()))
            .then_with(|| a_app.desktop_id.cmp(&b_app.desktop_id))
    });

    // Deduplicate by `desktop_id` keeping the highest-ranked entry before enforcing `max_ghosts`.
    let mut seen_desktop_ids = BTreeSet::new();
    let mut deduped_apps = Vec::with_capacity(max_ghosts);
    for (app, _) in matched_apps {
        if app.desktop_id.is_empty() || !seen_desktop_ids.insert(app.desktop_id.as_str()) {
            continue;
        }
        deduped_apps.push(app);
        if deduped_apps.len() >= max_ghosts {
            break;
        }
    }
    deduped_apps
}

/// Ranks matching overview items (ghost apps + open windows) for a non-empty filter query.
///
/// When `filter_query.trim().is_empty()`, returns all windows across `sections` in canonical
/// section order. When `best_window_score < GOOD_WINDOW_MATCH_THRESHOLD`, returns up to
/// `max_ghost_cards` strong matching desktop apps first followed by matched windows. Otherwise
/// returns matched windows first, followed by exact catalog matches from other applications
/// (capped by `max_ghost_cards`).
#[must_use]
pub fn rank_global_overview_items(
    sections: &[GlobalOverviewSectionInput],
    app_catalog: &[AppCatalogEntry],
    filter_query: &str,
    max_ghost_cards: usize,
) -> Vec<OverviewItemId> {
    let trimmed = filter_query.trim();
    if trimmed.is_empty() {
        return sections
            .iter()
            .flat_map(|sec| &sec.windows)
            .map(|win| OverviewItemId::Window(win.id))
            .collect();
    }
    let matched_windows = ranked_windows(sections, trimmed);
    let secondary_exact_only = is_secondary_exact_mode(&matched_windows);
    let max_ghosts = max_ghost_cards.min(MAX_GHOST_CARDS_HARD_CAP);

    let deduped_apps = ranked_apps(app_catalog, trimmed, max_ghosts, &matched_windows);

    let mut out = Vec::with_capacity(deduped_apps.len() + matched_windows.len());
    if secondary_exact_only {
        out.extend(
            matched_windows
                .into_iter()
                .map(|m| OverviewItemId::Window(m.win.id)),
        );
        out.extend(
            deduped_apps
                .into_iter()
                .map(|app| OverviewItemId::GhostApp(app.desktop_id.clone())),
        );
    } else {
        out.extend(
            deduped_apps
                .into_iter()
                .map(|app| OverviewItemId::GhostApp(app.desktop_id.clone())),
        );
        out.extend(
            matched_windows
                .into_iter()
                .map(|m| OverviewItemId::Window(m.win.id)),
        );
    }
    out
}
