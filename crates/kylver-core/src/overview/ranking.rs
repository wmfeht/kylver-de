// SPDX-License-Identifier: MIT

use super::*;

struct ScoredWindow<'a> {
    win: &'a GlobalOverviewWindow,
    score: i32,
    canonical_order: usize,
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

fn ranked_apps<'a>(
    app_catalog: &'a [AppCatalogEntry],
    trimmed: &str,
    max_ghosts: usize,
    best_window_score: i32,
) -> Vec<&'a AppCatalogEntry> {
    let mut matched_apps: Vec<(&AppCatalogEntry, i32)> =
        if max_ghosts > 0 && best_window_score < GOOD_WINDOW_MATCH_THRESHOLD {
            app_catalog
                .iter()
                .filter_map(|app| {
                    let score = score_app_catalog_entry(trimmed, app)?;
                    (score >= GOOD_APP_MATCH_THRESHOLD).then_some((app, score))
                })
                .collect()
        } else {
            Vec::new()
        };

    matched_apps.sort_by(|(a_app, a_score), (b_app, b_score)| {
        b_score
            .cmp(a_score)
            .then_with(|| b_app.pinned.cmp(&a_app.pinned))
            .then_with(|| b_app.recent_rank.cmp(&a_app.recent_rank))
            .then_with(|| a_app.name.to_lowercase().cmp(&b_app.name.to_lowercase()))
            .then_with(|| a_app.desktop_id.cmp(&b_app.desktop_id))
    });

    // Deduplicate by `desktop_id` keeping the highest-ranked entry before enforcing `max_ghosts`.
    let mut seen_desktop_ids = std::collections::BTreeSet::new();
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
/// section order. Otherwise returns up to `max_ghost_cards` strong matching desktop apps first
/// (iff `best_window_score < GOOD_WINDOW_MATCH_THRESHOLD`), followed by matched windows sorted by
/// `(score DESC, is_stash ASC, workspace ASC, canonical_order ASC)`.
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
    let best_window_score = matched_windows.first().map_or(0, |m| m.score);
    let max_ghosts = max_ghost_cards.min(MAX_GHOST_CARDS_HARD_CAP);

    let deduped_apps = ranked_apps(app_catalog, trimmed, max_ghosts, best_window_score);

    let mut out = Vec::with_capacity(deduped_apps.len() + matched_windows.len());
    for app in deduped_apps {
        out.push(OverviewItemId::GhostApp(app.desktop_id.clone()));
    }
    for m in matched_windows {
        out.push(OverviewItemId::Window(m.win.id));
    }
    out
}
